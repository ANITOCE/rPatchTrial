use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rpatchtrial::agent::{run_agent, AgentLimits};
use rpatchtrial::agent_tools::{Interrupted, ToolError, ToolExecutor, ToolOutcome};
use rpatchtrial::digest::sha256_digest;
use rpatchtrial::error::{ErrorCode, Stage};
use rpatchtrial::model::{
    initial_messages, Attempt, ModelClient, ModelRequest, ScriptedModel, ToolObservation,
};
use rpatchtrial::run_config::{parse_config, ResolvedConfig};
use rpatchtrial::run_record::{EndReason, Exhausted, ToolErrorCode, ToolInterrupt};
use rpatchtrial::task::{parse_task, Budgets};
use serde_json::{json, Value};

struct FakeTools {
    outcomes: VecDeque<ToolOutcome>,
    last: Option<ToolObservation>,
    executed: Vec<String>,
}

impl FakeTools {
    fn new(outcomes: Vec<ToolOutcome>) -> Self {
        Self {
            outcomes: outcomes.into(),
            last: None,
            executed: Vec::new(),
        }
    }
}

impl ToolExecutor for FakeTools {
    fn execute(&mut self, call: &rpatchtrial::model::ToolCall, _deadline: Instant) -> ToolOutcome {
        self.executed.push(call.name.clone());
        let outcome = self
            .outcomes
            .pop_front()
            .unwrap_or_else(|| ToolOutcome::failure(json!({}), ToolError::NotFound, "no outcome"));
        self.last = Some(outcome.observation());
        outcome
    }

    fn last_observation(&self) -> Option<ToolObservation> {
        self.last.clone()
    }
}

struct RecordingClient {
    inner: ScriptedModel,
    bodies: Rc<RefCell<Vec<Vec<u8>>>>,
}

impl ModelClient for RecordingClient {
    fn send(&mut self, request: &ModelRequest, timeout: Duration) -> Attempt {
        self.bodies.borrow_mut().push(request.body.clone());
        self.inner.send(request, timeout)
    }
}

fn scripted(steps: Value) -> ScriptedModel {
    ScriptedModel::from_bytes(
        json!({"schemaVersion": 1, "steps": steps})
            .to_string()
            .as_bytes(),
    )
    .expect("script")
}

fn config(max_requests: u64, max_retries: u64) -> ResolvedConfig {
    parse_config(
        json!({
            "schemaVersion": 1,
            "model": {"provider": "deepseek", "id": "deepseek-flash", "baseUrl": "https://api.deepseek.com"},
            "limits": {
                "wallClockSeconds": 60,
                "maxModelRequests": max_requests,
                "maxModelRetries": max_retries,
                "requestTimeoutSeconds": 5
            },
            "developmentTests": {"command": ["python3", "-m", "pytest", "-q"]}
        })
        .to_string()
        .as_bytes(),
        &Budgets {
            agent_wall_clock_seconds: 60,
            max_model_requests: max_requests,
        },
    )
    .expect("config")
}

fn messages() -> Vec<Value> {
    let task = parse_task(include_bytes!("../tasks/shipping-threshold/task.json").as_slice())
        .expect("task");
    initial_messages(
        &task,
        include_str!("../tasks/shipping-threshold/problem.md"),
    )
}

fn limits(max_requests: u64, max_retries: u64) -> AgentLimits {
    AgentLimits {
        deadline: Instant::now() + Duration::from_secs(30),
        max_requests,
        max_retries,
        request_timeout: Duration::from_secs(5),
    }
}

fn success(name: &str) -> ToolOutcome {
    let mut outcome = ToolOutcome::success(json!({}), format!("{name} ok"));
    outcome.exit_code = Some(0);
    outcome
}

fn commit_success(sha: &str) -> ToolOutcome {
    let mut outcome = ToolOutcome::success(json!({"paths": ["shipping.py"]}), "committed");
    outcome.commit_sha = Some(sha.to_string());
    outcome
}

#[test]
fn natural_end_without_tools_has_no_candidate() {
    let mut client = scripted(json!([{"respond": {"content": "done"}}]));
    let mut tools = FakeTools::new(vec![]);
    let outcome = run_agent(
        &mut client,
        &mut tools,
        &config(10, 2),
        messages(),
        limits(10, 2),
    );
    assert_eq!(outcome.requests.len(), 1);
    assert!(outcome.tools.is_empty());
    assert_eq!(outcome.end_reason, EndReason::EndedWithoutCandidate);
    assert_eq!(outcome.exhausted, None);
    assert_eq!(outcome.requests[0].turn, 1);
    assert!(outcome.requests[0].feedback.is_empty());
    assert_eq!(
        outcome.requests[0].status,
        rpatchtrial::run_record::RequestStatus::Ok
    );
}

#[test]
fn read_modify_test_commit_then_natural_end_builds_the_chain() {
    let mut client = scripted(json!([
        {"respond": {"toolCalls": [{"name": "read_file", "arguments": {"path": "shipping.py"}}]}},
        {"respond": {"toolCalls": [{"name": "write_file", "arguments": {"path": "shipping.py", "content": "fixed"}}]}},
        {"respond": {"toolCalls": [{"name": "run_tests", "arguments": {}}]}},
        {"respond": {"toolCalls": [{"name": "commit", "arguments": {"message": "fix", "paths": ["shipping.py"]}}]}},
        {"respond": {"content": "done"}}
    ]));
    let mut tools = FakeTools::new(vec![
        success("read"),
        success("write"),
        success("tests"),
        commit_success("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
    ]);
    let outcome = run_agent(
        &mut client,
        &mut tools,
        &config(10, 2),
        messages(),
        limits(10, 2),
    );
    assert_eq!(outcome.requests.len(), 5);
    assert_eq!(outcome.tools.len(), 4);
    assert_eq!(outcome.end_reason, EndReason::Submitted);
    assert_eq!(
        tools.executed,
        ["read_file", "write_file", "run_tests", "commit"]
    );
    for (index, tool) in outcome.tools.iter().enumerate() {
        assert_eq!(tool.seq, index as u64 + 1);
        assert_eq!(tool.turn, index as u64 + 1);
        assert_eq!(tool.request_index, index as u64 + 1);
    }
    let last = &outcome.requests.last().unwrap();
    assert!(last
        .feedback
        .iter()
        .any(|item| { item.tool_seq == 3 && item.call_id == outcome.tools[2].call_id }));
    assert_eq!(
        outcome.tools[3].commit_sha.as_deref(),
        Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
    );
    assert_eq!(last.turn, 5);
}

#[test]
fn retries_reuse_the_same_body_and_feedback_within_a_turn() {
    let bodies = Rc::new(RefCell::new(Vec::new()));
    let mut client = RecordingClient {
        inner: scripted(json!([
            {"respond": {"error": {"kind": "http", "status": 429, "message": "slow"}}},
            {"respond": {"toolCalls": [{"name": "read_file", "arguments": {"path": "shipping.py"}}]}},
            {"respond": {"content": "done"}}
        ])),
        bodies: bodies.clone(),
    };
    let mut tools = FakeTools::new(vec![success("read")]);
    let outcome = run_agent(
        &mut client,
        &mut tools,
        &config(10, 2),
        messages(),
        limits(10, 2),
    );
    assert_eq!(outcome.requests.len(), 3);
    assert_eq!(outcome.requests[0].turn, 1);
    assert_eq!(outcome.requests[1].turn, 1);
    assert_eq!(
        outcome.requests[0].input_digest,
        outcome.requests[1].input_digest
    );
    assert_eq!(outcome.requests[0].feedback, outcome.requests[1].feedback);
    assert_eq!(outcome.requests[2].turn, 2);
    assert_eq!(outcome.requests[2].feedback.len(), 1);
    assert_eq!(
        outcome.requests[0].status,
        rpatchtrial::run_record::RequestStatus::HttpError
    );
    let recorded = bodies.borrow();
    assert_eq!(
        sha256_digest(&recorded[0]),
        outcome.requests[0].input_digest
    );
    assert_eq!(recorded[0], recorded[1]);
    let second: Value = serde_json::from_slice(&recorded[2]).expect("body");
    let messages = second["messages"].as_array().expect("messages");
    let tool_message = messages
        .iter()
        .find(|message| message["role"] == json!("tool"))
        .expect("tool message");
    let content: Value = serde_json::from_str(
        tool_message["content"]
            .as_str()
            .expect("the tool result is a JSON string"),
    )
    .expect("tool result");
    assert_eq!(content["ok"], json!(true));
    assert_eq!(content["output"], json!("read ok"));
}

#[test]
fn tool_results_carry_their_status_into_the_request_body() {
    let bodies = Rc::new(RefCell::new(Vec::new()));
    let mut client = RecordingClient {
        inner: scripted(json!([
            {"respond": {"toolCalls": [{"name": "run_tests", "arguments": {}}]}},
            {"respond": {"toolCalls": [{"name": "read_file", "arguments": {"path": "missing.py"}}]}},
            {"respond": {"content": "done"}}
        ])),
        bodies: bodies.clone(),
    };
    let mut silent = ToolOutcome::success(json!({}), "");
    silent.exit_code = Some(1);
    let mut missing = ToolOutcome::success(json!({"path": "missing.py"}), "");
    missing.ok = false;
    missing.error_code = Some(ToolError::NotFound);
    let mut tools = FakeTools::new(vec![silent, missing]);
    let outcome = run_agent(
        &mut client,
        &mut tools,
        &config(10, 2),
        messages(),
        limits(10, 2),
    );
    assert_eq!(outcome.tools.len(), 2);
    let recorded = bodies.borrow();
    let tool_messages = |index: usize| -> Vec<Value> {
        let body: Value = serde_json::from_slice(&recorded[index]).expect("body");
        body["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .filter(|message| message["role"] == json!("tool"))
            .cloned()
            .collect()
    };
    // Both tools fail without printing anything; only the status tells them
    // apart, so the status must be inside the text the model receives.
    let second = tool_messages(2);
    assert_eq!(second.len(), 2);
    let tests: Value = serde_json::from_str(second[0]["content"].as_str().expect("JSON text"))
        .expect("run_tests result");
    assert_eq!(tests["ok"], json!(true));
    assert_eq!(tests["exitCode"], json!(1));
    assert_eq!(tests["errorCode"], Value::Null);
    let read: Value = serde_json::from_str(second[1]["content"].as_str().expect("JSON text"))
        .expect("read_file result");
    assert_eq!(read["ok"], json!(false));
    assert_eq!(read["errorCode"], json!("not-found"));
    assert_ne!(
        second[0]["content"], second[1]["content"],
        "silent success and silent failure must not share a body"
    );
    for (tool, message) in outcome.tools.iter().zip([&second[0], &second[1]]) {
        assert_eq!(message["content"], json!(tool.output));
        assert_eq!(sha256_digest(tool.output.as_bytes()), tool.output_sha256);
    }
}

#[test]
fn a_successful_commit_sends_its_sha_to_the_model() {
    let bodies = Rc::new(RefCell::new(Vec::new()));
    let mut client = RecordingClient {
        inner: scripted(json!([
            {"respond": {"toolCalls": [{"name": "commit", "arguments": {"message": "m", "paths": ["shipping.py"]}}]}},
            {"respond": {"content": "done"}}
        ])),
        bodies: bodies.clone(),
    };
    let sha = "cccccccccccccccccccccccccccccccccccccccc";
    let mut committed = commit_success(sha);
    // The free-form text is cut by the output limit; the structured SHA must
    // survive, because the next turn has to see the commit fact.
    committed.output = "truncated".to_string();
    committed.truncated = true;
    let mut tools = FakeTools::new(vec![committed]);
    let outcome = run_agent(
        &mut client,
        &mut tools,
        &config(10, 2),
        messages(),
        limits(10, 2),
    );
    assert_eq!(outcome.tools.len(), 1);
    let recorded = bodies.borrow();
    let body: Value = serde_json::from_slice(&recorded[1]).expect("body");
    let tool_message = body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| message["role"] == json!("tool"))
        .expect("tool message");
    let content: Value = serde_json::from_str(
        tool_message["content"]
            .as_str()
            .expect("the tool result is a JSON string"),
    )
    .expect("tool result");
    assert_eq!(content["ok"], json!(true));
    assert_eq!(content["commitSha"], json!(sha));
    assert_eq!(content["truncated"], json!(true));
}

#[test]
fn a_scripted_stand_in_burns_the_wall_clock_instead_of_answer_instantly() {
    // Two 3 s responses under a 1 s per-request cap and an 1.8 s wall clock:
    // the second attempt is clamped by the remaining budget and must stop the
    // run instead of letting a third request through.
    let mut client = scripted(json!([
        {"respond": {"delayMs": 3000, "content": "late"}},
        {"respond": {"delayMs": 3000, "content": "late"}},
        {"respond": {"content": "instant"}}
    ]));
    let cfg = config(10, 2);
    let mut tools = FakeTools::new(Vec::new());
    let limits = AgentLimits {
        deadline: Instant::now() + Duration::from_millis(1800),
        max_requests: 10,
        max_retries: 2,
        request_timeout: Duration::from_millis(1000),
    };
    let outcome = run_agent(&mut client, &mut tools, &cfg, messages(), limits);
    assert_eq!(
        outcome.requests.len(),
        2,
        "a third attempt must not be sent: {:?}",
        outcome
            .requests
            .iter()
            .map(|request| (request.status, request.budget_clamped))
            .collect::<Vec<_>>()
    );
    assert_eq!(outcome.end_reason, EndReason::BudgetExhausted);
    assert_eq!(outcome.exhausted, Some(Exhausted::WallClock));
    assert!(outcome.requests.last().expect("requests").budget_clamped);
}

#[test]
fn request_budget_exhaustion_stops_before_another_attempt() {
    let mut client = scripted(json!([
        {"respond": {"toolCalls": [{"name": "read_file", "arguments": {"path": "a"}}]}},
        {"respond": {"toolCalls": [{"name": "read_file", "arguments": {"path": "b"}}]}},
        {"respond": {"toolCalls": [{"name": "read_file", "arguments": {"path": "c"}}]}}
    ]));
    let mut tools = FakeTools::new(vec![success("a"), success("b")]);
    let outcome = run_agent(
        &mut client,
        &mut tools,
        &config(2, 2),
        messages(),
        limits(2, 2),
    );
    assert_eq!(outcome.requests.len(), 2);
    assert_eq!(outcome.end_reason, EndReason::BudgetExhausted);
    assert_eq!(outcome.exhausted, Some(Exhausted::Requests));
    assert_eq!(outcome.tools.len(), 2);
}

#[test]
fn expired_wall_clock_sends_nothing() {
    let mut client = scripted(json!([{"respond": {"content": "never"}}]));
    let mut tools = FakeTools::new(vec![]);
    let expired = AgentLimits {
        deadline: Instant::now(),
        max_requests: 5,
        max_retries: 2,
        request_timeout: Duration::from_secs(1),
    };
    let outcome = run_agent(&mut client, &mut tools, &config(5, 2), messages(), expired);
    assert!(outcome.requests.is_empty());
    assert_eq!(outcome.end_reason, EndReason::BudgetExhausted);
    assert_eq!(outcome.exhausted, Some(Exhausted::WallClock));
}

#[test]
fn a_tool_timeout_is_normal_feedback() {
    let mut client = scripted(json!([
        {"respond": {"toolCalls": [{"name": "run_tests", "arguments": {}}]}},
        {"respond": {"content": "done"}}
    ]));
    let mut timed_out = success("tests");
    timed_out.exit_code = Some(137);
    timed_out.interrupted = Some(Interrupted::ToolTimeout);
    let mut tools = FakeTools::new(vec![timed_out]);
    let outcome = run_agent(
        &mut client,
        &mut tools,
        &config(10, 2),
        messages(),
        limits(10, 2),
    );
    assert_eq!(outcome.tools.len(), 1);
    assert_eq!(
        outcome.tools[0].interrupted,
        Some(ToolInterrupt::ToolTimeout)
    );
    assert_eq!(outcome.end_reason, EndReason::EndedWithoutCandidate);
    assert_eq!(outcome.requests.len(), 2);
}

#[test]
fn a_budget_timeout_is_terminal() {
    let mut client = scripted(json!([
        {"respond": {"toolCalls": [{"name": "run_tests", "arguments": {}}]}},
        {"respond": {"content": "must not be requested"}}
    ]));
    let mut budget = success("tests");
    budget.interrupted = Some(Interrupted::BudgetTimeout);
    let mut tools = FakeTools::new(vec![budget]);
    let outcome = run_agent(
        &mut client,
        &mut tools,
        &config(10, 2),
        messages(),
        limits(10, 2),
    );
    assert_eq!(outcome.end_reason, EndReason::BudgetExhausted);
    assert_eq!(outcome.exhausted, Some(Exhausted::WallClock));
    assert_eq!(outcome.requests.len(), 1);
    assert_eq!(outcome.tools.len(), 1);
    assert_eq!(
        outcome.tools[0].interrupted,
        Some(ToolInterrupt::BudgetTimeout)
    );
}

#[test]
fn a_tool_environment_failure_is_terminal() {
    let mut client = scripted(json!([
        {"respond": {"toolCalls": [{"name": "run_tests", "arguments": {}}]}},
        {"respond": {"content": "never"}}
    ]));
    let mut fatal = success("tests");
    fatal.ok = false;
    fatal.fatal = Some(rpatchtrial::error::StageError::new(
        Stage::ToolEnvironment,
        ErrorCode::ToolEnvironment,
        "broken",
    ));
    let mut tools = FakeTools::new(vec![fatal]);
    let outcome = run_agent(
        &mut client,
        &mut tools,
        &config(10, 2),
        messages(),
        limits(10, 2),
    );
    assert_eq!(outcome.end_reason, EndReason::ToolEnvironmentFailure);
    assert_eq!(
        outcome.error.as_ref().map(|error| error.stage),
        Some(Stage::ToolEnvironment)
    );
    assert_eq!(outcome.requests.len(), 1);
}

#[test]
fn commit_unconfirmed_is_an_internal_error_without_budget_exhaustion() {
    let mut client = scripted(json!([
        {"respond": {"toolCalls": [{"name": "commit", "arguments": {"message": "fix", "paths": ["shipping.py"]}}]}},
        {"respond": {"content": "never"}}
    ]));
    let mut unconfirmed = ToolOutcome::failure(
        json!({"message": "fix", "paths": ["shipping.py"]}),
        ToolError::CommitUnconfirmed,
        "commit-unconfirmed",
    );
    unconfirmed.interrupted = None;
    unconfirmed.fatal = Some(rpatchtrial::error::StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "commit-unconfirmed",
    ));
    unconfirmed
        .warnings
        .push("HEAD may have advanced".to_string());
    let mut tools = FakeTools::new(vec![unconfirmed]);
    let outcome = run_agent(
        &mut client,
        &mut tools,
        &config(10, 2),
        messages(),
        limits(10, 2),
    );
    assert_eq!(outcome.end_reason, EndReason::InternalError);
    assert_eq!(outcome.exhausted, None);
    assert_eq!(
        outcome.error.as_ref().map(|error| error.code),
        Some(Some(ErrorCode::Internal))
    );
    assert_eq!(outcome.tools.len(), 1);
    assert_eq!(outcome.requests.len(), 1);
}

#[test]
fn retry_budget_is_bounded_and_the_last_failure_decides() {
    let mut client = scripted(json!([
        {"respond": {"error": {"kind": "http", "status": 429, "message": "1"}}},
        {"respond": {"error": {"kind": "http", "status": 429, "message": "2"}}},
        {"respond": {"error": {"kind": "http", "status": 429, "message": "3"}}},
        {"respond": {"content": "never"}}
    ]));
    let mut tools = FakeTools::new(vec![]);
    let outcome = run_agent(
        &mut client,
        &mut tools,
        &config(10, 2),
        messages(),
        limits(10, 2),
    );
    assert_eq!(outcome.requests.len(), 3);
    assert_eq!(outcome.end_reason, EndReason::ModelServiceError);
    assert_eq!(
        outcome.error.as_ref().map(|error| error.code),
        Some(Some(ErrorCode::ModelRateLimited))
    );
    assert!(outcome.requests.iter().all(|request| request.turn == 1));
}

#[test]
fn four_oh_one_is_not_retried() {
    let mut client = scripted(json!([
        {"respond": {"error": {"kind": "http", "status": 401, "message": "denied"}}},
        {"respond": {"content": "never"}}
    ]));
    let mut tools = FakeTools::new(vec![]);
    let outcome = run_agent(
        &mut client,
        &mut tools,
        &config(10, 2),
        messages(),
        limits(10, 2),
    );
    assert_eq!(outcome.requests.len(), 1);
    assert_eq!(outcome.end_reason, EndReason::ModelServiceError);
    assert_eq!(
        outcome.error.as_ref().map(|error| error.code),
        Some(Some(ErrorCode::ModelAuth))
    );
}

#[test]
fn tool_failures_are_recorded_as_stable_codes() {
    let mut client = scripted(json!([
        {"respond": {"toolCalls": [{"name": "read_file", "arguments": {"path": "missing"}}]}},
        {"respond": {"content": "done"}}
    ]));
    let mut tools = FakeTools::new(vec![ToolOutcome::failure(
        json!({"path": "missing"}),
        ToolError::NotFound,
        "missing",
    )]);
    let outcome = run_agent(
        &mut client,
        &mut tools,
        &config(10, 2),
        messages(),
        limits(10, 2),
    );
    assert_eq!(outcome.tools[0].error_code, Some(ToolErrorCode::NotFound));
    assert_eq!(
        outcome.tools[0].output_sha256,
        sha256_digest(outcome.tools[0].output.as_bytes())
    );
}
