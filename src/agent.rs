//! The agent loop: turns, attempts, budgets and tool dispatch.

use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value};

use crate::agent_tools::{Interrupted, ToolError, ToolExecutor, ToolOutcome};
use crate::digest;
use crate::error::{ErrorCode, Stage};
use crate::ids;
use crate::model::{
    build_request_body, Attempt, FailureKind, ModelClient, ModelFailure, ModelRequest,
    ModelResponse,
};
use crate::run_config::ResolvedConfig;
use crate::run_record::{
    canonical_feedback_digest, EndReason, Exhausted, FeedbackItem, RequestError, RequestRecord,
    RequestStatus, RequestToolCall, RunError, ToolErrorCode, ToolInterrupt, ToolRecord,
};

/// Loop bounds fixed by the run configuration.
#[derive(Debug, Clone)]
pub struct AgentLimits {
    pub deadline: Instant,
    pub max_requests: u64,
    pub max_retries: u64,
    pub request_timeout: Duration,
}

/// Facts produced by one agent loop.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentOutcome {
    pub requests: Vec<RequestRecord>,
    pub tools: Vec<ToolRecord>,
    pub end_reason: EndReason,
    pub error: Option<RunError>,
    pub exhausted: Option<Exhausted>,
    pub warnings: Vec<String>,
    pub wall_clock_ms: u64,
}

/// Runs the model/tool loop until a natural end, a budget boundary or a
/// terminal tool failure.
pub fn run_agent(
    client: &mut dyn ModelClient,
    executor: &mut dyn ToolExecutor,
    config: &ResolvedConfig,
    initial_messages: Vec<Value>,
    limits: AgentLimits,
) -> AgentOutcome {
    let started = Instant::now();
    let mut messages = initial_messages;
    let mut requests: Vec<RequestRecord> = Vec::new();
    let mut tools: Vec<ToolRecord> = Vec::new();
    let mut warnings = Vec::new();
    let mut turn = 1;
    #[allow(unused_mut)]
    let mut end_reason: EndReason;
    let mut error = None;
    let mut exhausted = None;

    'agent: loop {
        if requests.len() as u64 >= limits.max_requests {
            end_reason = EndReason::BudgetExhausted;
            exhausted = Some(Exhausted::Requests);
            break;
        }
        if Instant::now() >= limits.deadline {
            end_reason = EndReason::BudgetExhausted;
            exhausted = Some(Exhausted::WallClock);
            break;
        }
        let body = build_request_body(&config.model, &messages);
        let input_digest = digest::sha256_digest(&body);
        let feedback = feedback_for(&tools, turn);
        let feedback_digest = canonical_feedback_digest(&tools, &feedback)
            .unwrap_or_else(|| digest::sha256_digest(b""));
        let mut retries = 0;
        loop {
            if requests.len() as u64 >= limits.max_requests {
                end_reason = EndReason::BudgetExhausted;
                exhausted = Some(Exhausted::Requests);
                break 'agent;
            }
            let now = Instant::now();
            if now >= limits.deadline {
                end_reason = EndReason::BudgetExhausted;
                exhausted = Some(Exhausted::WallClock);
                break 'agent;
            }
            let remaining = limits.deadline.saturating_duration_since(now);
            let effective = limits.request_timeout.min(remaining);
            let budget_clamped = remaining <= limits.request_timeout;
            let started_at = ids::format_utc(SystemTime::now());
            let attempt_started = Instant::now();
            let attempt = client.send(
                &ModelRequest {
                    body: body.clone(),
                    last_tool: executor.last_observation(),
                },
                effective,
            );
            let duration_ms = attempt_started.elapsed().as_millis() as u64;
            let index = requests.len() as u64 + 1;
            requests.push(request_record(
                &tools,
                index,
                turn,
                started_at,
                duration_ms,
                &attempt,
                budget_clamped,
                input_digest.clone(),
                feedback.clone(),
                feedback_digest.clone(),
            ));
            match attempt {
                Attempt::Ok(response) => {
                    if Instant::now() >= limits.deadline {
                        end_reason = EndReason::BudgetExhausted;
                        exhausted = Some(Exhausted::WallClock);
                        break 'agent;
                    }
                    if response.tool_calls.is_empty() {
                        end_reason = if tools.iter().any(|tool| tool.name == "commit" && tool.ok) {
                            EndReason::Submitted
                        } else {
                            EndReason::EndedWithoutCandidate
                        };
                        break 'agent;
                    }
                    messages.push(assistant_message(&response));
                    for call in response.tool_calls {
                        let tool_started_at = ids::format_utc(SystemTime::now());
                        let tool_started = Instant::now();
                        let outcome = executor.execute(&call, limits.deadline);
                        let seq = tools.len() as u64 + 1;
                        let result_text = tool_result_text(&outcome);
                        let output_sha256 = digest::sha256_digest(result_text.as_bytes());
                        let record = ToolRecord {
                            seq,
                            turn,
                            request_index: index,
                            call_id: call.id.clone(),
                            name: call.name.clone(),
                            input: outcome.input.clone(),
                            ok: outcome.ok,
                            commit_sha: outcome.commit_sha.clone(),
                            error_code: outcome.error_code.map(map_tool_error),
                            output: result_text.clone(),
                            output_sha256,
                            output_truncated: outcome.truncated,
                            interrupted: outcome.interrupted.map(map_interrupt),
                            started_at: tool_started_at,
                            duration_ms: tool_started.elapsed().as_millis() as u64,
                        };
                        tools.push(record);
                        warnings.extend(outcome.warnings.iter().cloned());
                        messages.push(tool_message(&call.id, &result_text));
                        if let Some(fatal) = outcome.fatal {
                            error = Some(RunError {
                                stage: fatal.stage,
                                code: fatal.code,
                                message: fatal.message.clone(),
                            });
                            end_reason = if fatal.stage == Stage::ToolEnvironment
                                || outcome.interrupted == Some(Interrupted::StopUnconfirmed)
                            {
                                EndReason::ToolEnvironmentFailure
                            } else {
                                EndReason::InternalError
                            };
                            warnings.push(fatal.message);
                            break 'agent;
                        }
                        if let Some(interrupted) = outcome.interrupted {
                            match interrupted {
                                Interrupted::ToolTimeout => {}
                                Interrupted::BudgetTimeout => {
                                    end_reason = EndReason::BudgetExhausted;
                                    exhausted = Some(Exhausted::WallClock);
                                    break 'agent;
                                }
                                Interrupted::StopUnconfirmed => {
                                    end_reason = EndReason::ToolEnvironmentFailure;
                                    error = Some(RunError {
                                        stage: Stage::ToolEnvironment,
                                        code: Some(ErrorCode::ToolEnvironment),
                                        message:
                                            "the execution group could not be confirmed stopped"
                                                .to_string(),
                                    });
                                    break 'agent;
                                }
                            }
                        }
                    }
                    turn += 1;
                    break;
                }
                Attempt::Err(failure) => {
                    if budget_clamped && failure.kind == FailureKind::Timeout {
                        end_reason = EndReason::BudgetExhausted;
                        exhausted = Some(Exhausted::WallClock);
                        break 'agent;
                    }
                    let can_retry = failure.retryable()
                        && retries < limits.max_retries
                        && (requests.len() as u64) < limits.max_requests
                        && Instant::now() < limits.deadline;
                    if can_retry {
                        retries += 1;
                        continue;
                    }
                    end_reason = EndReason::ModelServiceError;
                    error = Some(request_error(&failure));
                    break 'agent;
                }
            }
        }
    }

    AgentOutcome {
        requests,
        tools,
        end_reason,
        error,
        exhausted,
        warnings,
        wall_clock_ms: started.elapsed().as_millis() as u64,
    }
}

fn feedback_for(tools: &[ToolRecord], turn: u64) -> Vec<FeedbackItem> {
    tools
        .iter()
        .filter(|tool| tool.turn < turn)
        .map(|tool| FeedbackItem {
            tool_seq: tool.seq,
            call_id: tool.call_id.clone(),
            output_sha256: tool.output_sha256.clone(),
        })
        .collect()
}

fn request_error(failure: &ModelFailure) -> RunError {
    RunError {
        stage: Stage::ModelService,
        code: Some(failure.code),
        message: failure.message.clone(),
    }
}

#[allow(clippy::too_many_arguments)]
fn request_record(
    _tools: &[ToolRecord],
    index: u64,
    turn: u64,
    started_at: String,
    duration_ms: u64,
    attempt: &Attempt,
    budget_clamped: bool,
    input_digest: String,
    feedback: Vec<FeedbackItem>,
    feedback_digest: String,
) -> RequestRecord {
    match attempt {
        Attempt::Ok(response) => RequestRecord {
            index,
            turn,
            started_at,
            duration_ms,
            status: RequestStatus::Ok,
            http_status: Some(200),
            budget_clamped,
            input_digest,
            feedback_digest,
            feedback,
            finish_reason: response.finish_reason.clone(),
            tool_calls: response
                .tool_calls
                .iter()
                .map(|call| RequestToolCall {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                })
                .collect(),
            usage: response.usage,
            error: None,
        },
        Attempt::Err(failure) => RequestRecord {
            index,
            turn,
            started_at,
            duration_ms,
            status: match failure.kind {
                FailureKind::Transport => RequestStatus::TransportError,
                FailureKind::Http => RequestStatus::HttpError,
                FailureKind::Timeout => RequestStatus::Timeout,
            },
            http_status: failure.http_status,
            budget_clamped,
            input_digest,
            feedback_digest,
            feedback,
            finish_reason: None,
            tool_calls: Vec::new(),
            usage: None,
            error: Some(RequestError {
                code: failure.code.as_str().to_string(),
                message: failure.message.clone(),
            }),
        },
    }
}

/// Builds the assistant message that carries the model's tool calls.
pub fn assistant_message(response: &ModelResponse) -> Value {
    json!({
        "role": "assistant",
        "content": response.content,
        "tool_calls": response.tool_calls.iter().map(|call| json!({
            "id": call.id,
            "type": "function",
            "function": {"name": call.name, "arguments": call.arguments}
        })).collect::<Vec<_>>()
    })
}

/// Builds the tool message returned to the model.
pub fn tool_message(call_id: &str, output: &str) -> Value {
    json!({"role": "tool", "tool_call_id": call_id, "content": output})
}

/// Renders one tool result as the JSON text the model receives.
///
/// Contract (`model-tools.md` §3) makes the tool result a JSON object, so a
/// silent failure (`ok=false` with no output) can never look like a silent
/// success. `tools[].output` stores this same text, which keeps the canonical
/// feedback digest able to rebuild the exact message that was sent.
pub fn tool_result_text(outcome: &ToolOutcome) -> String {
    let mut result = json!({
        "ok": outcome.ok,
        "output": outcome.output,
        "truncated": outcome.truncated,
        "errorCode": outcome.error_code.map(|code| code.as_str()),
    });
    if let Some(exit_code) = outcome.exit_code {
        result["exitCode"] = json!(exit_code);
    }
    // The structured SHA stays outside the truncation limit, so the model sees
    // the commit fact even when the free-form text was cut.
    if let Some(commit_sha) = &outcome.commit_sha {
        result["commitSha"] = json!(commit_sha);
    }
    serde_json::to_string(&result).unwrap_or_default()
}

fn map_tool_error(code: ToolError) -> ToolErrorCode {
    ToolErrorCode::lookup(code.as_str()).unwrap_or(ToolErrorCode::UnknownTool)
}

fn map_interrupt(interrupted: Interrupted) -> ToolInterrupt {
    match interrupted {
        Interrupted::ToolTimeout => ToolInterrupt::ToolTimeout,
        Interrupted::BudgetTimeout => ToolInterrupt::BudgetTimeout,
        Interrupted::StopUnconfirmed => ToolInterrupt::StopUnconfirmed,
    }
}
