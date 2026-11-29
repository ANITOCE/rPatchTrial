//! Run configuration parsing and effective limits.
//!
//! Contract: `specs/002-agent-run-loop/contracts/run-config.schema.json` and
//! `data-model.md` §1.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, Result, Stage, StageError};
use crate::task::Budgets;

pub const DEFAULT_API_KEY_ENV: &str = "DEEPSEEK_API_KEY";
pub const DEFAULT_BASE_URL: &str = "https://api.deepseek.com";
pub const DEFAULT_MODEL_ID: &str = "deepseek-flash";
pub const DEFAULT_WORKDIR: &str = "/workspace/repo";
pub const SCRIPT_BASE_URL: &str = "script://";

/// Resolved model settings stored in the run record (never the key itself).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelConfig {
    pub provider: String,
    pub id: String,
    pub base_url: String,
    pub thinking: Thinking,
    pub temperature: f64,
    pub api_key_env: String,
}

/// This phase only accepts non-thinking mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Thinking {
    Disabled,
}

/// Effective budgets after merging the configuration with the task budget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Limits {
    pub wall_clock_seconds: u64,
    pub max_model_requests: u64,
    pub max_model_retries: u64,
    pub request_timeout_seconds: u64,
    pub tool_timeout_seconds: u64,
    pub max_tool_output_bytes: u64,
    pub max_file_read_bytes: u64,
}

/// Fixed development-test command; the model cannot override it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DevelopmentTests {
    pub command: Vec<String>,
    pub workdir: String,
    pub timeout_seconds: u64,
}

/// Parsed, defaulted and budget-clamped configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResolvedConfig {
    pub model: ModelConfig,
    pub limits: Limits,
    pub development_tests: DevelopmentTests,
}

impl ResolvedConfig {
    /// Marks the record as driven by the deterministic scripted model.
    pub fn use_scripted_model(&mut self) {
        self.model.provider = "script".to_string();
        self.model.base_url = SCRIPT_BASE_URL.to_string();
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawConfig {
    schema_version: u32,
    model: RawModel,
    #[serde(default)]
    limits: RawLimits,
    development_tests: RawDevelopmentTests,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawModel {
    provider: String,
    id: String,
    base_url: String,
    thinking: Option<String>,
    temperature: Option<f64>,
    api_key_env: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawLimits {
    wall_clock_seconds: Option<u64>,
    max_model_requests: Option<u64>,
    max_model_retries: Option<u64>,
    request_timeout_seconds: Option<u64>,
    tool_timeout_seconds: Option<u64>,
    max_tool_output_bytes: Option<u64>,
    max_file_read_bytes: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawDevelopmentTests {
    command: Vec<String>,
    workdir: Option<String>,
    timeout_seconds: Option<u64>,
}

fn schema_error(message: impl Into<String>) -> StageError {
    StageError::new(Stage::AgentInput, ErrorCode::RunConfigSchema, message)
}

fn positive(name: &str, value: u64) -> Result<u64> {
    if value == 0 {
        return Err(schema_error(format!("{name} must be positive")));
    }
    Ok(value)
}

fn non_empty(name: &str, value: String) -> Result<String> {
    if value.trim().is_empty() {
        return Err(schema_error(format!("{name} must not be empty")));
    }
    Ok(value)
}

fn validate_base_url(value: &str) -> Result<()> {
    let rest = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
        .ok_or_else(|| schema_error(format!("baseUrl {value:?} must be http or https")))?;
    if rest.is_empty() || rest.starts_with('/') {
        return Err(schema_error(format!("baseUrl {value:?} has no host")));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') || authority.chars().any(char::is_whitespace)
    {
        return Err(schema_error(format!(
            "baseUrl {value:?} must not carry user information or whitespace"
        )));
    }
    Ok(())
}

fn validate_api_key_env(value: &str) -> Result<()> {
    let mut chars = value.chars();
    let valid = matches!(chars.next(), Some(first) if first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_');
    if !valid {
        return Err(schema_error(format!(
            "apiKeyEnv {value:?} is not a valid environment variable name"
        )));
    }
    Ok(())
}

fn validate_workdir(value: &str) -> Result<()> {
    // `/workspace`, `/workspace/`, `/workspace/repo/`, repeated separators and
    // `.` segments all resolve to a directory below the workspace, so they stay
    // valid; only a path that climbs out of `/workspace` or contains whitespace
    // or a backslash is rejected.
    if value.contains('\\') || value.chars().any(char::is_whitespace) {
        return Err(schema_error(format!(
            "workdir {value:?} must stay at or below /workspace"
        )));
    }
    let Some(rest) = value.strip_prefix("/workspace") else {
        return Err(schema_error(format!(
            "workdir {value:?} must stay at or below /workspace"
        )));
    };
    if !(rest.is_empty() || rest.starts_with('/')) {
        return Err(schema_error(format!(
            "workdir {value:?} must stay at or below /workspace"
        )));
    }
    let mut depth = 0usize;
    for segment in rest.split('/').filter(|segment| !segment.is_empty()) {
        match segment {
            "." => {}
            ".." => {
                if depth == 0 {
                    return Err(schema_error(format!(
                        "workdir {value:?} must stay at or below /workspace"
                    )));
                }
                depth -= 1;
            }
            _ => depth += 1,
        }
    }
    Ok(())
}

/// Parses and validates run-configuration bytes.
///
/// Unknown fields, wrong types and exit-level mistakes are
/// `agent-input`/`run-config-parse`; semantic violations are
/// `agent-input`/`run-config-schema`.
pub fn parse_config(bytes: &[u8], budgets: &Budgets) -> Result<ResolvedConfig> {
    let raw: RawConfig = serde_json::from_slice(bytes).map_err(|error| {
        let category = error.classify();
        let code = if category == serde_json::error::Category::Data {
            ErrorCode::RunConfigSchema
        } else {
            ErrorCode::RunConfigParse
        };
        StageError::new(
            Stage::AgentInput,
            code,
            format!("run configuration is not valid: {error}"),
        )
    })?;
    if raw.schema_version != 1 {
        return Err(schema_error(format!(
            "schemaVersion must be 1, found {}",
            raw.schema_version
        )));
    }
    if raw.model.provider != "deepseek" {
        return Err(schema_error(format!(
            "provider {:?} is not supported",
            raw.model.provider
        )));
    }
    let id = non_empty("model.id", raw.model.id)?;
    validate_base_url(&raw.model.base_url)?;
    let thinking = match raw.model.thinking.as_deref() {
        None | Some("disabled") => Thinking::Disabled,
        Some(other) => {
            return Err(schema_error(format!(
                "thinking {other:?} is not supported; only \"disabled\" is accepted"
            )))
        }
    };
    let temperature = raw.model.temperature.unwrap_or(0.2);
    if !temperature.is_finite() || !(0.0..=2.0).contains(&temperature) {
        return Err(schema_error("temperature must be between 0.0 and 2.0"));
    }
    let api_key_env = raw
        .model
        .api_key_env
        .unwrap_or_else(|| DEFAULT_API_KEY_ENV.to_string());
    validate_api_key_env(&api_key_env)?;

    let command = if raw.development_tests.command.is_empty() {
        return Err(schema_error("developmentTests.command must not be empty"));
    } else if raw.development_tests.command.iter().any(String::is_empty) {
        return Err(schema_error(
            "developmentTests.command items must not be empty",
        ));
    } else {
        raw.development_tests.command
    };
    let workdir = raw
        .development_tests
        .workdir
        .unwrap_or_else(|| DEFAULT_WORKDIR.to_string());
    validate_workdir(&workdir)?;
    let development_timeout = positive(
        "developmentTests.timeoutSeconds",
        raw.development_tests.timeout_seconds.unwrap_or(120),
    )?;

    let limits = &raw.limits;
    let wall_clock_seconds = limits
        .wall_clock_seconds
        .map(|value| positive("limits.wallClockSeconds", value))
        .transpose()?
        .unwrap_or(budgets.agent_wall_clock_seconds)
        .min(budgets.agent_wall_clock_seconds);
    let max_model_requests = limits
        .max_model_requests
        .map(|value| positive("limits.maxModelRequests", value))
        .transpose()?
        .unwrap_or(budgets.max_model_requests)
        .min(budgets.max_model_requests);
    let max_model_retries = limits.max_model_retries.unwrap_or(2);
    let request_timeout_seconds = positive(
        "limits.requestTimeoutSeconds",
        limits.request_timeout_seconds.unwrap_or(300),
    )?;
    let tool_timeout_seconds = positive(
        "limits.toolTimeoutSeconds",
        limits.tool_timeout_seconds.unwrap_or(120),
    )?;
    let max_tool_output_bytes = positive(
        "limits.maxToolOutputBytes",
        limits.max_tool_output_bytes.unwrap_or(16384),
    )?;
    let max_file_read_bytes = positive(
        "limits.maxFileReadBytes",
        limits.max_file_read_bytes.unwrap_or(65536),
    )?;

    Ok(ResolvedConfig {
        model: ModelConfig {
            provider: "deepseek".to_string(),
            id,
            base_url: raw.model.base_url,
            thinking,
            temperature,
            api_key_env,
        },
        limits: Limits {
            wall_clock_seconds,
            max_model_requests,
            max_model_retries,
            request_timeout_seconds,
            tool_timeout_seconds,
            max_tool_output_bytes,
            max_file_read_bytes,
        },
        development_tests: DevelopmentTests {
            command,
            workdir,
            timeout_seconds: development_timeout,
        },
    })
}

/// Reads and parses a run-configuration file.
pub fn load_config(path: &Path, budgets: &Budgets) -> Result<ResolvedConfig> {
    let bytes = fs::read(path).map_err(|error| {
        StageError::new(
            Stage::AgentInput,
            ErrorCode::RunConfigParse,
            format!("cannot read {}: {error}", path.display()),
        )
    })?;
    parse_config(&bytes, budgets)
}
