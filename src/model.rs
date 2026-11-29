//! Model client boundary: DeepSeek transport and the scripted model.
//!
//! Contract: `specs/002-agent-run-loop/contracts/model-tools.md`.
//!
//! The loop owns retries and budgets; a client performs exactly one HTTP
//! attempt per [`ModelClient::send`] call.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::ErrorCode;
use crate::run_config::ModelConfig;
use crate::task::TaskRecord;

/// Token usage reported by the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

/// One structured tool call requested by the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Raw JSON argument string exactly as the model produced it.
    pub arguments: String,
}

/// Parsed successful response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelResponse {
    pub content: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: Option<String>,
    pub usage: Option<TokenUsage>,
}

/// How one attempt failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailureKind {
    Transport,
    Http,
    Timeout,
}

/// A failed attempt, already mapped to the contract error code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelFailure {
    pub kind: FailureKind,
    pub http_status: Option<u16>,
    pub code: ErrorCode,
    pub message: String,
}

impl ModelFailure {
    pub fn retryable(&self) -> bool {
        match self.kind {
            FailureKind::Transport | FailureKind::Timeout => true,
            FailureKind::Http => self
                .http_status
                .is_some_and(|status| status == 429 || (500..=599).contains(&status)),
        }
    }
}

/// Result of exactly one HTTP attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attempt {
    Ok(ModelResponse),
    Err(ModelFailure),
}

/// What the last executed tool produced; scripted `match` assertions use it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ToolObservation {
    pub ok: bool,
    pub error_code: Option<String>,
    pub exit_code: Option<i32>,
    pub output: String,
}

/// An outbound request whose `body` is the exact byte sequence to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRequest {
    pub body: Vec<u8>,
    pub last_tool: Option<ToolObservation>,
}

/// One model service; the loop owns retries.
pub trait ModelClient {
    fn send(&mut self, request: &ModelRequest, timeout: Duration) -> Attempt;
}

/// The five tools exposed to the model.
pub fn tool_definitions() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "Read a text file below /workspace/repo.",
                "parameters": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["path"],
                    "properties": { "path": { "type": "string" } }
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "write_file",
                "description": "Write a text file below /workspace/repo.",
                "parameters": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["path", "content"],
                    "properties": {
                        "path": { "type": "string" },
                        "content": { "type": "string" }
                    }
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "delete_file",
                "description": "Delete one file below /workspace/repo.",
                "parameters": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["path"],
                    "properties": { "path": { "type": "string" } }
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "run_tests",
                "description": "Run the fixed development test command.",
                "parameters": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {}
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "commit",
                "description": "Commit exactly one declared file path.",
                "parameters": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["message", "paths"],
                    "properties": {
                        "message": { "type": "string", "minLength": 1 },
                        "paths": {
                            "type": "array",
                            "minItems": 1,
                            "items": { "type": "string" }
                        }
                    }
                }
            }
        }
    ])
}

/// Serializes the exact request body for one conversation turn.
pub fn build_request_body(config: &ModelConfig, messages: &[Value]) -> Vec<u8> {
    let body = json!({
        "model": config.id,
        "messages": messages,
        "tools": tool_definitions(),
        "tool_choice": "auto",
        "stream": false,
        "temperature": config.temperature,
        "thinking": { "type": "disabled" }
    });
    serde_json::to_vec(&body).expect("a JSON value always serializes")
}

/// System and user messages that start the conversation.
pub fn initial_messages(task: &TaskRecord, problem_statement: &str) -> Vec<Value> {
    let system = format!(
        "You are the coding agent for task {} {}.\n\
         Work only inside /workspace/repo and never read /inputs or /grading.\n\
         Use the provided tools to read, edit, delete and test files.\n\
         `commit` accepts exactly one literal file path; after a commit, stop \
         calling tools to finish.\n\nTask statement:\n{}",
        task.task_id, task.task_version, problem_statement
    );
    vec![
        json!({ "role": "system", "content": system }),
        json!({ "role": "user", "content": "Begin the task." }),
    ]
}

/// Maps a non-success HTTP status to the contract code.
pub fn map_http_status(status: u16) -> ModelFailure {
    let (code, message) = match status {
        401 => (
            ErrorCode::ModelAuth,
            "the model service rejected the credential",
        ),
        402 => (ErrorCode::ModelQuota, "the model service reports no quota"),
        429 => (
            ErrorCode::ModelRateLimited,
            "the model service is rate limiting",
        ),
        500..=599 => (
            ErrorCode::ModelUnavailable,
            "the model service is unavailable",
        ),
        _ => (
            ErrorCode::ModelResponse,
            "the model service returned an unexpected status",
        ),
    };
    ModelFailure {
        kind: FailureKind::Http,
        http_status: Some(status),
        code,
        message: format!("{message} (HTTP {status})"),
    }
}

/// Parses a successful `chat/completions` body.
pub fn parse_chat_response(bytes: &[u8]) -> std::result::Result<ModelResponse, ModelFailure> {
    let value: Value = serde_json::from_slice(bytes).map_err(|error| ModelFailure {
        kind: FailureKind::Http,
        http_status: None,
        code: ErrorCode::ModelResponse,
        message: format!("response is not valid JSON: {error}"),
    })?;
    let message = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .filter(|message| message.is_object())
        .ok_or_else(|| ModelFailure {
            kind: FailureKind::Http,
            http_status: None,
            code: ErrorCode::ModelResponse,
            message: "response has no choices[0].message object".to_string(),
        })?;
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut tool_calls = Vec::new();
    match message.get("tool_calls") {
        None | Some(Value::Null) => {}
        Some(Value::Array(calls)) => {
            for call in calls {
                let id = call.get("id").and_then(Value::as_str).unwrap_or_default();
                let function = call.get("function").cloned().unwrap_or(Value::Null);
                let name = function
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if id.is_empty() || name.is_empty() {
                    return Err(ModelFailure {
                        kind: FailureKind::Http,
                        http_status: None,
                        code: ErrorCode::ModelResponse,
                        message: "tool call is missing id or function.name".to_string(),
                    });
                }
                // A stand-in for "no arguments" would turn a malformed call into
                // a valid no-argument tool call, so a non-string is a protocol
                // error.
                let Some(arguments) = function.get("arguments").and_then(Value::as_str) else {
                    return Err(ModelFailure {
                        kind: FailureKind::Http,
                        http_status: None,
                        code: ErrorCode::ModelResponse,
                        message: format!("tool call {id} has no string function.arguments"),
                    });
                };
                tool_calls.push(ToolCall {
                    id: id.to_string(),
                    name: name.to_string(),
                    arguments: arguments.to_string(),
                });
            }
        }
        // An object or scalar here is a protocol error: treating it as "no
        // calls" would end the run as if the model had finished.
        Some(_) => {
            return Err(ModelFailure {
                kind: FailureKind::Http,
                http_status: None,
                code: ErrorCode::ModelResponse,
                message: "message.tool_calls must be an array".to_string(),
            })
        }
    }
    let finish_reason = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("finish_reason"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let usage = value.get("usage").and_then(parse_usage);
    Ok(ModelResponse {
        content,
        tool_calls,
        finish_reason,
        usage,
    })
}

fn parse_usage(value: &Value) -> Option<TokenUsage> {
    Some(TokenUsage {
        prompt_tokens: value.get("prompt_tokens")?.as_u64()?,
        completion_tokens: value.get("completion_tokens")?.as_u64()?,
        total_tokens: value.get("total_tokens")?.as_u64()?,
    })
}

/// DeepSeek OpenAI-compatible client.
///
/// A `current_thread` runtime keeps the existing synchronous CLI and grading
/// orchestration unchanged. Each [`ModelClient::send`] performs exactly one
/// HTTP attempt.
pub struct DeepSeekClient {
    endpoint: String,
    api_key: String,
    http: reqwest::Client,
    runtime: tokio::runtime::Runtime,
}

impl DeepSeekClient {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        let base_url = base_url.into();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a current-thread runtime can always be built");
        Self {
            endpoint: format!("{}/chat/completions", base_url.trim_end_matches('/')),
            api_key: api_key.into(),
            http: reqwest::Client::new(),
            runtime,
        }
    }
}

impl ModelClient for DeepSeekClient {
    fn send(&mut self, request: &ModelRequest, timeout: Duration) -> Attempt {
        let http = self.http.clone();
        let endpoint = self.endpoint.clone();
        let api_key = self.api_key.clone();
        let body = request.body.clone();
        let result = self.runtime.block_on(async move {
            http.post(endpoint)
                .bearer_auth(api_key)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .timeout(timeout)
                .body(body)
                .send()
                .await
        });
        let response = match result {
            Ok(response) => response,
            Err(error) => {
                let kind = if error.is_timeout() {
                    FailureKind::Timeout
                } else {
                    FailureKind::Transport
                };
                return Attempt::Err(ModelFailure {
                    kind,
                    http_status: None,
                    code: ErrorCode::ModelUnavailable,
                    message: error.to_string(),
                });
            }
        };
        let status = response.status();
        if !status.is_success() {
            return Attempt::Err(map_http_status(status.as_u16()));
        }
        let bytes = match self.runtime.block_on(response.bytes()) {
            Ok(bytes) => bytes,
            Err(error) => {
                let kind = if error.is_timeout() {
                    FailureKind::Timeout
                } else {
                    FailureKind::Transport
                };
                return Attempt::Err(ModelFailure {
                    kind,
                    http_status: Some(status.as_u16()),
                    code: ErrorCode::ModelUnavailable,
                    message: error.to_string(),
                });
            }
        };
        match parse_chat_response(&bytes) {
            Ok(response) => Attempt::Ok(response),
            Err(mut failure) => {
                failure.http_status = Some(status.as_u16());
                Attempt::Err(failure)
            }
        }
    }
}

/// One step of a deterministic script.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScriptStep {
    #[serde(default, rename = "match")]
    pub r#match: Option<ScriptMatch>,
    pub respond: ScriptRespond,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScriptMatch {
    pub last_tool_ok: Option<bool>,
    pub last_tool_error_code: Option<String>,
    pub last_tool_exit_code: Option<i32>,
    pub last_tool_output_contains: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScriptRespond {
    pub content: Option<String>,
    pub tool_calls: Option<Vec<ScriptToolCall>>,
    pub error: Option<ScriptError>,
    pub delay_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScriptToolCall {
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScriptError {
    pub kind: String,
    pub status: Option<u16>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelScript {
    pub schema_version: u32,
    pub steps: Vec<ScriptStep>,
}

/// Deterministic model that consumes one step per HTTP attempt.
#[derive(Debug)]
pub struct ScriptedModel {
    script: ModelScript,
    next: usize,
}

impl ScriptedModel {
    pub fn from_bytes(bytes: &[u8]) -> crate::error::Result<Self> {
        let script: ModelScript = serde_json::from_slice(bytes).map_err(|error| {
            crate::error::StageError::new(
                crate::error::Stage::AgentInput,
                ErrorCode::RunConfigParse,
                format!("model script is not valid: {error}"),
            )
        })?;
        if script.schema_version != 1 {
            return Err(crate::error::StageError::new(
                crate::error::Stage::AgentInput,
                ErrorCode::RunConfigParse,
                format!(
                    "model script schemaVersion must be 1, found {}",
                    script.schema_version
                ),
            ));
        }
        // The record schema requires a non-empty tool name in both
        // `requests[].toolCalls[].name` and `tools[].name`, so a stand-in that
        // could emit an empty one may never run.
        for (index, step) in script.steps.iter().enumerate() {
            for call in step.respond.tool_calls.iter().flatten() {
                if call.name.trim().is_empty() {
                    return Err(crate::error::StageError::new(
                        crate::error::Stage::AgentInput,
                        ErrorCode::RunConfigParse,
                        format!("model script step {} has an empty tool name", index + 1),
                    ));
                }
            }
        }
        Ok(Self { script, next: 0 })
    }

    pub fn from_path(path: &std::path::Path) -> crate::error::Result<Self> {
        let bytes = std::fs::read(path).map_err(|error| {
            crate::error::StageError::new(
                crate::error::Stage::AgentInput,
                ErrorCode::RunConfigParse,
                format!("cannot read {}: {error}", path.display()),
            )
        })?;
        Self::from_bytes(&bytes)
    }
}

fn match_failure(message: impl Into<String>) -> ModelFailure {
    ModelFailure {
        kind: FailureKind::Http,
        http_status: None,
        code: ErrorCode::ModelResponse,
        message: message.into(),
    }
}

impl ModelClient for ScriptedModel {
    fn send(&mut self, request: &ModelRequest, timeout: Duration) -> Attempt {
        let Some(step) = self.script.steps.get(self.next) else {
            return Attempt::Err(match_failure("step-exhausted"));
        };
        self.next += 1;
        if let Some(assertion) = &step.r#match {
            let observed = request.last_tool.clone().unwrap_or_default();
            if assertion.last_tool_ok.is_some_and(|ok| ok != observed.ok)
                || assertion
                    .last_tool_error_code
                    .as_deref()
                    .is_some_and(|code| observed.error_code.as_deref() != Some(code))
                || assertion
                    .last_tool_exit_code
                    .is_some_and(|code| observed.exit_code != Some(code))
                || assertion
                    .last_tool_output_contains
                    .as_deref()
                    .is_some_and(|needle| !observed.output.contains(needle))
            {
                return Attempt::Err(match_failure("step-match-failed"));
            }
        }
        if let Some(delay) = step.respond.delay_ms {
            let delay = Duration::from_millis(delay);
            if delay > timeout {
                // Behave like the real client: an attempt that cannot finish
                // inside the caller's deadline burns that deadline and then
                // reports a retryable timeout.
                std::thread::sleep(timeout);
                return Attempt::Err(ModelFailure {
                    kind: FailureKind::Timeout,
                    http_status: None,
                    code: ErrorCode::ModelUnavailable,
                    message: format!(
                        "scripted response needs {delay:?}, which exceeds the {timeout:?} deadline"
                    ),
                });
            }
            std::thread::sleep(delay);
        }
        if let Some(error) = &step.respond.error {
            return Attempt::Err(match error.kind.as_str() {
                "transport" => ModelFailure {
                    kind: FailureKind::Transport,
                    http_status: None,
                    code: ErrorCode::ModelUnavailable,
                    message: error.message.clone(),
                },
                "http" => {
                    let mut failure = map_http_status(error.status.unwrap_or(500));
                    failure.message = error.message.clone();
                    failure
                }
                _ => match_failure(format!("unknown scripted error kind {:?}", error.kind)),
            });
        }
        let tool_calls = step
            .respond
            .tool_calls
            .clone()
            .unwrap_or_default()
            .into_iter()
            .enumerate()
            .map(|(index, call)| ToolCall {
                id: format!("call-{}-{}", self.next, index + 1),
                name: call.name,
                arguments: serde_json::to_string(&call.arguments)
                    .expect("a JSON value always serializes"),
            })
            .collect();
        Attempt::Ok(ModelResponse {
            content: step.respond.content.clone(),
            tool_calls,
            finish_reason: None,
            usage: None,
        })
    }
}
