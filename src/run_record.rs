//! The run record: types, invariants, verification and atomic writes.
//!
//! Contract: `specs/002-agent-run-loop/contracts/run-record.schema.json` and
//! `data-model.md` §2.

use std::fs;
use std::io::Write as _;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::digest;
use crate::error::{ErrorCode, Result, Stage, StageError};
use crate::ids;
use crate::model::TokenUsage;
use crate::record::{CheckStatus, RecordViolation, TaskSnapshot};
use crate::run_config::ResolvedConfig;
use crate::task;

pub mod rules {
    pub const SCHEMA_VERSION: &str = "run-schema-version";
    pub const RUN_ID: &str = "run-id";
    pub const TIMESTAMP: &str = "timestamp";
    pub const REQUESTS: &str = "requests";
    pub const REQUEST_SHAPE: &str = "request-shape";
    pub const RETRY_SHAPE: &str = "retry-shape";
    pub const FEEDBACK_BINDING: &str = "feedback-binding";
    pub const FEEDBACK_DIGEST: &str = "feedback-digest";
    pub const TOOL_DIGEST: &str = "tool-output-digest";
    pub const TOOL_TURN: &str = "tool-turn";
    pub const CANDIDATE: &str = "candidate";
    pub const COMMIT_UNCONFIRMED: &str = "commit-unconfirmed";
    pub const COMMIT_PAIRING: &str = "commit-pairing";
    pub const GRADING_CANDIDATE: &str = "grading-requires-candidate";
    pub const END_MATRIX: &str = "end-matrix";
    pub const GRADING_STAGE: &str = "grading-stage";
    pub const EXHAUSTED: &str = "exhausted";
    pub const ERROR_REASON: &str = "error-reason";
    pub const INPUT_FAILURE: &str = "input-failure-shape";
    pub const BASELINE: &str = "baseline-sha";
    pub const REGRADABLE: &str = "regradable-facts";
    pub const SECRET: &str = "secret-exclusion";
    pub const CLEANUP: &str = "cleanup-evidence";
    pub const INTERRUPT: &str = "interrupt-terminal";
    pub const CONFIG: &str = "config-limits";
    pub const ARTIFACTS: &str = "artifacts";
    pub const TASK_SOURCE: &str = "task-source";
    pub const ANCHORED_TASK: &str = "anchored-task";
}

/// `kind` of a run record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunKind {
    Run,
}

/// Terminal classification of one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EndReason {
    Submitted,
    InputFailure,
    EndedWithoutCandidate,
    BudgetExhausted,
    ToolEnvironmentFailure,
    ModelServiceError,
    InternalError,
}

impl EndReason {
    pub fn as_str(self) -> &'static str {
        match self {
            EndReason::Submitted => "submitted",
            EndReason::InputFailure => "input-failure",
            EndReason::EndedWithoutCandidate => "ended-without-candidate",
            EndReason::BudgetExhausted => "budget-exhausted",
            EndReason::ToolEnvironmentFailure => "tool-environment-failure",
            EndReason::ModelServiceError => "model-service-error",
            EndReason::InternalError => "internal-error",
        }
    }
}

/// Why the loop stopped before its natural end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Exhausted {
    Requests,
    WallClock,
}

/// HTTP attempt status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RequestStatus {
    Ok,
    TransportError,
    HttpError,
    Timeout,
}

/// Stable tool error codes accepted by the record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolErrorCode {
    NotFound,
    NotAFile,
    PathOutsideWorkspace,
    WriteVerifyFailed,
    NothingToCommit,
    PathNotAllowed,
    InvalidArguments,
    UnknownTool,
    CommitUnconfirmed,
}

impl ToolErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ToolErrorCode::NotFound => "not-found",
            ToolErrorCode::NotAFile => "not-a-file",
            ToolErrorCode::PathOutsideWorkspace => "path-outside-workspace",
            ToolErrorCode::WriteVerifyFailed => "write-verify-failed",
            ToolErrorCode::NothingToCommit => "nothing-to-commit",
            ToolErrorCode::PathNotAllowed => "path-not-allowed",
            ToolErrorCode::InvalidArguments => "invalid-arguments",
            ToolErrorCode::UnknownTool => "unknown-tool",
            ToolErrorCode::CommitUnconfirmed => "commit-unconfirmed",
        }
    }

    pub fn lookup(value: &str) -> Option<Self> {
        [
            Self::NotFound,
            Self::NotAFile,
            Self::PathOutsideWorkspace,
            Self::WriteVerifyFailed,
            Self::NothingToCommit,
            Self::PathNotAllowed,
            Self::InvalidArguments,
            Self::UnknownTool,
            Self::CommitUnconfirmed,
        ]
        .into_iter()
        .find(|code| code.as_str() == value)
    }
}

/// How a tool was interrupted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolInterrupt {
    ToolTimeout,
    BudgetTimeout,
    StopUnconfirmed,
}

/// Why a run has no candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AbsentReason {
    NoCommit,
    EmptyDiff,
    CommitUnconfirmed,
}

/// First failed regradability precondition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RegradableReason {
    RecordMissing,
    RecordLockConflict,
    RecordUnreadable,
    RecordIdMismatch,
    TaskSourceMissing,
    SnapshotMissing,
    SnapshotDigestMismatch,
    SnapshotMismatch,
    CandidateMissing,
    CandidateMismatch,
}

/// Grading outcome mirrored from the grade record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GradingOutcome {
    Passed,
    Failed,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunTaskSource {
    pub file: String,
    pub base_dir: String,
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Usage {
    pub requests_used: u64,
    pub wall_clock_ms: u64,
    pub exhausted: Option<Exhausted>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommitRecord {
    pub tool_seq: u64,
    pub sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Submission {
    pub commit: Option<String>,
    pub commits: Vec<CommitRecord>,
    pub absent_reason: Option<AbsentReason>,
}

impl Submission {
    pub fn none(reason: AbsentReason) -> Self {
        Self {
            commit: None,
            commits: Vec::new(),
            absent_reason: Some(reason),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CandidateRecord {
    pub commit: String,
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FeedbackItem {
    pub tool_seq: u64,
    pub call_id: String,
    pub output_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RequestToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RequestError {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RequestRecord {
    pub index: u64,
    pub turn: u64,
    pub started_at: String,
    pub duration_ms: u64,
    pub status: RequestStatus,
    pub http_status: Option<u16>,
    pub budget_clamped: bool,
    pub input_digest: String,
    pub feedback_digest: String,
    pub feedback: Vec<FeedbackItem>,
    pub finish_reason: Option<String>,
    pub tool_calls: Vec<RequestToolCall>,
    pub usage: Option<TokenUsage>,
    pub error: Option<RequestError>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolRecord {
    pub seq: u64,
    pub turn: u64,
    pub request_index: u64,
    pub call_id: String,
    pub name: String,
    pub input: Value,
    pub ok: bool,
    pub commit_sha: Option<String>,
    pub error_code: Option<ToolErrorCode>,
    pub output: String,
    pub output_sha256: String,
    pub output_truncated: bool,
    pub interrupted: Option<ToolInterrupt>,
    pub started_at: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EnvironmentRecord {
    pub host_os: String,
    pub docker_context: Option<String>,
    pub docker_server_version: Option<String>,
    pub image_id: Option<String>,
    pub image_platform: Option<String>,
    pub container_id: Option<String>,
    pub baseline_sha: Option<String>,
}

impl EnvironmentRecord {
    pub fn host_only() -> Self {
        Self {
            host_os: std::env::consts::OS.to_string(),
            docker_context: None,
            docker_server_version: None,
            image_id: None,
            image_platform: None,
            container_id: None,
            baseline_sha: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunCheck {
    pub id: String,
    pub executed: bool,
    pub status: Option<CheckStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GradingBinding {
    pub record_id: Option<String>,
    pub record_dir: Option<String>,
    pub attempted: bool,
    pub outcome: GradingOutcome,
    pub stage: Option<Stage>,
    pub regradable: bool,
    pub regradable_reason: Option<RegradableReason>,
    pub checks: Vec<RunCheck>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunError {
    pub stage: Stage,
    pub code: Option<ErrorCode>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CleanupFacts {
    pub attempted: bool,
    pub container_removed: Option<bool>,
    pub verified: bool,
    pub message: Option<String>,
}

impl CleanupFacts {
    pub fn not_attempted() -> Self {
        Self {
            attempted: false,
            container_removed: None,
            verified: false,
            message: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunTiming {
    pub started_at: String,
    pub finished_at: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Artifacts {
    pub dir: String,
    pub task: Option<String>,
    pub task_anchored: Option<String>,
    pub config: String,
    pub candidate: Option<String>,
    pub grading_record_dir: Option<String>,
}

impl Artifacts {
    pub fn at(dir: impl Into<String>) -> Self {
        Self {
            dir: dir.into(),
            task: None,
            task_anchored: None,
            config: "config.json".to_string(),
            candidate: None,
            grading_record_dir: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunRecord {
    pub schema_version: u32,
    pub run_id: String,
    pub kind: RunKind,
    pub created_at: String,
    pub task_source: Option<RunTaskSource>,
    pub task: Option<TaskSnapshot>,
    pub config: ResolvedConfig,
    pub usage: Usage,
    pub end_reason: EndReason,
    pub submission: Submission,
    pub candidate: Option<CandidateRecord>,
    pub requests: Vec<RequestRecord>,
    pub tools: Vec<ToolRecord>,
    pub environment: EnvironmentRecord,
    pub grading: Option<GradingBinding>,
    pub error: Option<RunError>,
    pub cleanup: CleanupFacts,
    pub timing: RunTiming,
    pub artifacts: Artifacts,
    pub warnings: Vec<String>,
}

impl RunRecord {
    pub fn new(
        run_id: impl Into<String>,
        created_at: impl Into<String>,
        config: ResolvedConfig,
    ) -> Self {
        let created_at = created_at.into();
        Self {
            schema_version: 1,
            run_id: run_id.into(),
            kind: RunKind::Run,
            created_at: created_at.clone(),
            task_source: None,
            task: None,
            config,
            usage: Usage {
                requests_used: 0,
                wall_clock_ms: 0,
                exhausted: None,
            },
            end_reason: EndReason::EndedWithoutCandidate,
            submission: Submission::none(AbsentReason::NoCommit),
            candidate: None,
            requests: Vec::new(),
            tools: Vec::new(),
            environment: EnvironmentRecord::host_only(),
            grading: None,
            error: None,
            cleanup: CleanupFacts::not_attempted(),
            timing: RunTiming {
                started_at: created_at.clone(),
                finished_at: created_at,
                duration_ms: 0,
            },
            artifacts: Artifacts::at("."),
            warnings: Vec::new(),
        }
    }

    /// Verifies every §2.6 invariant, recomputing output and feedback
    /// digests from the recorded bytes.
    pub fn validate(&self) -> std::result::Result<(), RecordViolation> {
        validate(self)
    }

    pub fn to_json_pretty(&self) -> Result<String> {
        let mut json = serde_json::to_string_pretty(self).map_err(|error| {
            StageError::new(
                Stage::Internal,
                ErrorCode::Internal,
                format!("cannot serialize run record: {error}"),
            )
        })?;
        json.push('\n');
        Ok(json)
    }

    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self> {
        serde_json::from_slice(bytes).map_err(|error| {
            StageError::new(
                Stage::Internal,
                ErrorCode::Internal,
                format!("run.json is not a valid run record: {error}"),
            )
        })
    }

    pub fn exit_code(&self) -> i32 {
        if let Some(grading) = &self.grading {
            return match grading.outcome {
                GradingOutcome::Passed => 0,
                GradingOutcome::Failed => 1,
                GradingOutcome::Error => 2,
            };
        }
        match self.end_reason {
            EndReason::Submitted | EndReason::InputFailure => 2,
            EndReason::EndedWithoutCandidate | EndReason::BudgetExhausted => 3,
            EndReason::ToolEnvironmentFailure
            | EndReason::ModelServiceError
            | EndReason::InternalError => 2,
        }
    }

    pub fn verify_dir(&self, dir: &Path) -> std::result::Result<(), RecordViolation> {
        verify_dir(self, dir)
    }

    pub fn canonical_feedback_digest(&self, feedback: &[FeedbackItem]) -> Option<String> {
        canonical_feedback_digest(&self.tools, feedback)
    }
}

/// Writes many files into the run directory, rejecting partial `run.json`.
pub fn write_artifact(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    fs::create_dir_all(dir).map_err(|error| {
        StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("cannot create run directory {}: {error}", dir.display()),
        )
    })?;
    let path = dir.join(name);
    fs::write(&path, bytes).map_err(|error| {
        StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("cannot write {}: {error}", path.display()),
        )
    })
}

/// Atomically writes `run.json`.
pub fn write_record(dir: &Path, record: &RunRecord) -> Result<()> {
    fs::create_dir_all(dir).map_err(|error| {
        StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("cannot create run directory {}: {error}", dir.display()),
        )
    })?;
    let json = record.to_json_pretty()?;
    let temporary = dir.join(format!(".run.json.{}.tmp", std::process::id()));
    let destination = dir.join("run.json");
    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
        if destination.exists() {
            fs::remove_file(&destination)?;
        }
        fs::rename(&temporary, &destination)
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temporary);
        return Err(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("cannot write {}: {error}", destination.display()),
        ));
    }
    Ok(())
}

pub fn read_record(dir: &Path) -> Result<RunRecord> {
    let path = dir.join("run.json");
    let bytes = fs::read(&path).map_err(|error| {
        StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("cannot read {}: {error}", path.display()),
        )
    })?;
    RunRecord::from_json_bytes(&bytes)
}

/// Exclusive `<records-dir>/.run.lock`.
#[derive(Debug)]
pub struct RunRootLock {
    path: std::path::PathBuf,
}

impl Drop for RunRootLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub fn lock_run_root(records_root: &Path) -> Result<RunRootLock> {
    fs::create_dir_all(records_root).map_err(|error| {
        StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!(
                "cannot create records directory {}: {error}",
                records_root.display()
            ),
        )
    })?;
    let path = records_root.join(".run.lock");
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut file) => {
            let _ = writeln!(file, "pid={}", std::process::id());
            let _ = writeln!(
                file,
                "started={}",
                ids::format_utc(std::time::SystemTime::now())
            );
            Ok(RunRootLock { path })
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Err(StageError::new(
            Stage::Internal,
            ErrorCode::RecordLockConflict,
            format!("run root {} is locked", records_root.display()),
        )),
        Err(error) => Err(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("cannot lock run root {}: {error}", records_root.display()),
        )),
    }
}

fn fail(rule: &'static str, detail: impl Into<String>) -> RecordViolation {
    RecordViolation::new(rule, detail)
}

fn is_sha(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn validate(record: &RunRecord) -> std::result::Result<(), RecordViolation> {
    if record.schema_version != 1 {
        return Err(fail(rules::SCHEMA_VERSION, "schemaVersion must be 1"));
    }
    if ids::parse_record_id(&record.run_id).is_none() {
        return Err(fail(
            rules::RUN_ID,
            "runId does not match the record format",
        ));
    }
    if !ids::is_rfc3339_utc(&record.created_at)
        || !ids::is_rfc3339_utc(&record.timing.started_at)
        || !ids::is_rfc3339_utc(&record.timing.finished_at)
    {
        return Err(fail(rules::TIMESTAMP, "timestamps must be RFC 3339 UTC"));
    }
    let limits = &record.config.limits;
    if limits.wall_clock_seconds == 0
        || limits.max_model_requests == 0
        || limits.request_timeout_seconds == 0
        || limits.tool_timeout_seconds == 0
        || limits.max_tool_output_bytes == 0
        || limits.max_file_read_bytes == 0
        || record.config.development_tests.command.is_empty()
    {
        return Err(fail(
            rules::CONFIG,
            "resolved configuration is not effective",
        ));
    }

    if record.usage.requests_used != record.requests.len() as u64 {
        return Err(fail(
            rules::REQUESTS,
            "requestsUsed differs from requests length",
        ));
    }
    if record.usage.requests_used > limits.max_model_requests {
        return Err(fail(
            rules::REQUESTS,
            "requestsUsed exceeds the configured limit",
        ));
    }
    let mut previous_turn = 0;
    for (position, request) in record.requests.iter().enumerate() {
        if request.index != position as u64 + 1 {
            return Err(fail(
                rules::REQUEST_SHAPE,
                "indexes must be contiguous from 1",
            ));
        }
        if request.turn == 0 || request.turn > previous_turn + 1 {
            return Err(fail(
                rules::REQUEST_SHAPE,
                "turn must start at 1 and grow by at most one",
            ));
        }
        previous_turn = request.turn;
        if let Some(500..=599) = request.http_status {
            if request.status != RequestStatus::HttpError {
                return Err(fail(
                    rules::REQUEST_SHAPE,
                    "5xx responses must be recorded as http-error",
                ));
            }
        }
        if !digest::is_digest(&request.input_digest) || !digest::is_digest(&request.feedback_digest)
        {
            return Err(fail(rules::REQUEST_SHAPE, "request digests must be sha256"));
        }
    }
    for (position, request) in record.requests.iter().enumerate() {
        if let Some(previous) = position.checked_sub(1).map(|index| &record.requests[index]) {
            if previous.turn == request.turn
                && (previous.input_digest != request.input_digest
                    || previous.feedback != request.feedback
                    || previous.feedback_digest != request.feedback_digest)
            {
                return Err(fail(
                    rules::RETRY_SHAPE,
                    "attempts in the same turn must resend the same body and feedback",
                ));
            }
        }
    }

    for (position, tool) in record.tools.iter().enumerate() {
        if tool.seq != position as u64 + 1 {
            return Err(fail(
                rules::TOOL_TURN,
                "tool sequence must be contiguous from 1",
            ));
        }
        let actual = digest::sha256_digest(tool.output.as_bytes());
        if actual != tool.output_sha256 {
            return Err(fail(
                rules::TOOL_DIGEST,
                format!("tool {} output digest does not match", tool.seq),
            ));
        }
        let Some(request) = record
            .requests
            .iter()
            .find(|request| request.index == tool.request_index)
        else {
            return Err(fail(
                rules::TOOL_TURN,
                format!("tool {} points at a missing request", tool.seq),
            ));
        };
        if tool.turn != request.turn {
            return Err(fail(
                rules::TOOL_TURN,
                format!("tool {} turn differs from its request", tool.seq),
            ));
        }
        if tool.name == "commit" && tool.commit_sha.is_some() && !tool.ok {
            return Err(fail(
                rules::COMMIT_PAIRING,
                "a failed commit tool must not carry a commitSha",
            ));
        }
    }
    if let Some(last_turn) = record.requests.iter().map(|request| request.turn).max() {
        if record.tools.iter().any(|tool| tool.turn > last_turn) {
            return Err(fail(
                rules::TOOL_TURN,
                "a tool turn exceeds the last request turn",
            ));
        }
    }

    for request in &record.requests {
        let expected: Vec<FeedbackItem> = record
            .tools
            .iter()
            .filter(|tool| tool.turn < request.turn)
            .map(|tool| FeedbackItem {
                tool_seq: tool.seq,
                call_id: tool.call_id.clone(),
                output_sha256: tool.output_sha256.clone(),
            })
            .collect();
        if request.feedback != expected {
            return Err(fail(
                rules::FEEDBACK_BINDING,
                format!(
                    "request {} feedback is not the cumulative tool history",
                    request.index
                ),
            ));
        }
        let Some(actual) = canonical_feedback_digest(&record.tools, &request.feedback) else {
            return Err(fail(
                rules::FEEDBACK_DIGEST,
                format!(
                    "request {} feedback points at a missing tool",
                    request.index
                ),
            ));
        };
        if actual != request.feedback_digest {
            return Err(fail(
                rules::FEEDBACK_DIGEST,
                format!(
                    "request {} feedbackDigest does not recompute",
                    request.index
                ),
            ));
        }
    }

    validate_commit_endpoints(record)?;
    validate_commit_unconfirmed(record)?;

    if record.grading.is_some() && record.candidate.is_none() {
        return Err(fail(
            rules::GRADING_CANDIDATE,
            "a grading binding requires a candidate",
        ));
    }
    if let Some(grading) = &record.grading {
        if !grading.attempted {
            return Err(fail(rules::GRADING_STAGE, "grading.attempted must be true"));
        }
        match grading.outcome {
            GradingOutcome::Passed if grading.stage.is_some() => {
                return Err(fail(rules::GRADING_STAGE, "passed grading has no stage"))
            }
            GradingOutcome::Failed
                if !matches!(
                    grading.stage,
                    None | Some(Stage::PatchScope) | Some(Stage::PatchApply)
                ) =>
            {
                return Err(fail(
                    rules::GRADING_STAGE,
                    "failed grading only allows patch stages",
                ))
            }
            GradingOutcome::Error
                if grading.stage.is_none()
                    || matches!(
                        grading.stage,
                        Some(Stage::PatchScope) | Some(Stage::PatchApply)
                    ) =>
            {
                return Err(fail(
                    rules::GRADING_STAGE,
                    "error grading requires a non-patch stage",
                ))
            }
            _ => {}
        }
        if grading.regradable && grading.regradable_reason.is_some() {
            return Err(fail(
                rules::REGRADABLE,
                "a regradable run must not carry a reason",
            ));
        }
        if !grading.regradable && grading.regradable_reason.is_none() {
            return Err(fail(
                rules::REGRADABLE,
                "a non-regradable run must carry the first failed reason",
            ));
        }
        if grading.record_id.is_none() && grading.regradable {
            return Err(fail(
                rules::REGRADABLE,
                "recordId null implies not regradable",
            ));
        }
        for check in &grading.checks {
            if check.executed != check.status.is_some() {
                return Err(fail(
                    rules::GRADING_STAGE,
                    "executed checks carry a status and unexecuted ones do not",
                ));
            }
        }
    }

    match record.end_reason {
        EndReason::BudgetExhausted => {
            if record.usage.exhausted.is_none() {
                return Err(fail(
                    rules::EXHAUSTED,
                    "budget-exhausted requires usage.exhausted",
                ));
            }
        }
        _ => {
            if record.usage.exhausted.is_some() {
                return Err(fail(
                    rules::EXHAUSTED,
                    "usage.exhausted is only valid for budget-exhausted",
                ));
            }
        }
    }

    validate_error_reason(record)?;
    validate_matrix(record)?;

    if let Some(baseline) = &record.environment.baseline_sha {
        let task_baseline = record
            .task
            .as_ref()
            .map(|task| task.baseline_commit.as_str())
            .unwrap_or_default();
        if baseline != task_baseline {
            return Err(fail(
                rules::BASELINE,
                "environment.baselineSha differs from the task baseline",
            ));
        }
    }

    validate_cleanup(record)?;
    validate_interrupt(record)?;
    validate_artifacts(record)?;

    if let Ok(value) = std::env::var(&record.config.model.api_key_env) {
        if !value.is_empty() {
            let serialized = serde_json::to_string(record).unwrap_or_default();
            if serialized.contains(&value) {
                return Err(fail(
                    rules::SECRET,
                    "the record contains the model credential",
                ));
            }
        }
    }
    Ok(())
}

fn validate_commit_endpoints(record: &RunRecord) -> std::result::Result<(), RecordViolation> {
    let successful: Vec<&ToolRecord> = record
        .tools
        .iter()
        .filter(|tool| tool.name == "commit" && tool.ok)
        .collect();
    if record.submission.commits.len() != successful.len() {
        return Err(fail(
            rules::COMMIT_PAIRING,
            "commits[] does not pair with successful commit tools",
        ));
    }
    for (index, (commit, tool)) in record
        .submission
        .commits
        .iter()
        .zip(successful.iter())
        .enumerate()
    {
        if commit.tool_seq != tool.seq
            || tool.commit_sha.as_deref() != Some(commit.sha.as_str())
            || tool.commit_sha.as_deref().is_none_or(|sha| !is_sha(sha))
        {
            return Err(fail(
                rules::COMMIT_PAIRING,
                format!("commit {index} does not pair with its tool"),
            ));
        }
    }
    let baseline = record.environment.baseline_sha.as_deref();
    let mut seen = std::collections::HashSet::new();
    for commit in &record.submission.commits {
        if !is_sha(&commit.sha)
            || baseline == Some(commit.sha.as_str())
            || !seen.insert(commit.sha.as_str())
        {
            return Err(fail(
                rules::COMMIT_PAIRING,
                "commit SHAs must be unique, well formed and different from the baseline",
            ));
        }
    }
    match (&record.candidate, &record.submission) {
        (None, submission) => {
            if submission.absent_reason.is_none() || submission.commit.is_some() {
                return Err(fail(
                    rules::CANDIDATE,
                    "a missing candidate requires an absentReason and no commit",
                ));
            }
        }
        (Some(candidate), submission) => {
            if submission.absent_reason.is_some() || submission.commit.is_none() {
                return Err(fail(
                    rules::CANDIDATE,
                    "a candidate requires absentReason null and a commit",
                ));
            }
            if candidate.path != "candidate.patch"
                || candidate.bytes == 0
                || !digest::is_digest(&candidate.sha256)
                || !is_sha(&candidate.commit)
            {
                return Err(fail(rules::CANDIDATE, "candidate fields are invalid"));
            }
            let Some(last) = submission.commits.last() else {
                return Err(fail(rules::CANDIDATE, "candidate has no commit history"));
            };
            if submission.commit.as_deref() != Some(candidate.commit.as_str())
                || last.sha != candidate.commit
            {
                return Err(fail(
                    rules::CANDIDATE,
                    "candidate.commit must equal submission.commit and the last commit",
                ));
            }
        }
    }
    Ok(())
}

fn validate_commit_unconfirmed(record: &RunRecord) -> std::result::Result<(), RecordViolation> {
    let unconfirmed: Vec<&ToolRecord> = record
        .tools
        .iter()
        .filter(|tool| tool.error_code == Some(ToolErrorCode::CommitUnconfirmed))
        .collect();
    for tool in &unconfirmed {
        if tool.name != "commit"
            || tool.ok
            || tool.commit_sha.is_some()
            || tool.interrupted.is_some()
        {
            return Err(fail(
                rules::COMMIT_UNCONFIRMED,
                "commit-unconfirmed is only valid on a failed, uninterrupted commit tool",
            ));
        }
    }
    let top_level_unconfirmed = record
        .error
        .as_ref()
        .and_then(|error| error.code)
        .is_some_and(|code| code == ErrorCode::CommitUnconfirmed);
    if record.submission.absent_reason != Some(AbsentReason::CommitUnconfirmed) {
        if !unconfirmed.is_empty() {
            return Err(fail(
                rules::COMMIT_UNCONFIRMED,
                "a commit-unconfirmed tool requires the matching absentReason",
            ));
        }
        if top_level_unconfirmed {
            return Err(fail(
                rules::COMMIT_UNCONFIRMED,
                "a top-level commit-unconfirmed requires the matching absentReason",
            ));
        }
        return Ok(());
    }
    if unconfirmed.len() != 1 {
        return Err(fail(
            rules::COMMIT_UNCONFIRMED,
            "exactly one commit tool must carry commit-unconfirmed",
        ));
    }
    let tool = unconfirmed[0];
    if record.tools.last().map(|last| last.seq) != Some(tool.seq) {
        return Err(fail(
            rules::COMMIT_UNCONFIRMED,
            "the unconfirmed commit must be the last tool",
        ));
    }
    if record
        .requests
        .iter()
        .any(|request| request.index > tool.request_index)
    {
        return Err(fail(
            rules::INTERRUPT,
            "no request may follow an unconfirmed commit",
        ));
    }
    if record.end_reason != EndReason::InternalError
        || record.error.as_ref().is_none_or(|error| {
            error.stage != Stage::Internal || error.code != Some(ErrorCode::CommitUnconfirmed)
        })
    {
        return Err(fail(
            rules::COMMIT_UNCONFIRMED,
            "commit-unconfirmed requires the internal/commit-unconfirmed error",
        ));
    }
    if record.candidate.is_some() || record.grading.is_some() {
        return Err(fail(
            rules::COMMIT_UNCONFIRMED,
            "commit-unconfirmed cannot retain a candidate or grading",
        ));
    }
    if record.warnings.is_empty() {
        return Err(fail(
            rules::COMMIT_UNCONFIRMED,
            "commit-unconfirmed must warn that HEAD may have advanced",
        ));
    }
    Ok(())
}

fn validate_error_reason(record: &RunRecord) -> std::result::Result<(), RecordViolation> {
    let error = record.error.as_ref();
    match record.end_reason {
        EndReason::Submitted | EndReason::EndedWithoutCandidate | EndReason::BudgetExhausted => {
            if error.is_some() {
                return Err(fail(
                    rules::ERROR_REASON,
                    "this end reason must not carry a top-level error",
                ));
            }
        }
        EndReason::InputFailure => {
            let Some(error) = error else {
                return Err(fail(rules::ERROR_REASON, "input-failure requires an error"));
            };
            let allowed = if error.stage == Stage::Internal {
                error.code == Some(ErrorCode::RecordLockConflict)
            } else {
                matches!(
                    error.stage,
                    Stage::TaskInput | Stage::Environment | Stage::AgentInput
                ) && error.code != Some(ErrorCode::RecordLockConflict)
            };
            if !allowed {
                return Err(fail(
                    rules::ERROR_REASON,
                    "input-failure allows task-input/environment/agent-input or the run-root lock",
                ));
            }
        }
        EndReason::ToolEnvironmentFailure => {
            let Some(error) = error else {
                return Err(fail(
                    rules::ERROR_REASON,
                    "tool-environment-failure requires an error",
                ));
            };
            if !matches!(error.stage, Stage::Environment | Stage::ToolEnvironment) {
                return Err(fail(
                    rules::ERROR_REASON,
                    "tool-environment-failure must name environment or tool-environment",
                ));
            }
        }
        EndReason::ModelServiceError => {
            if error.is_none_or(|error| error.stage != Stage::ModelService) {
                return Err(fail(
                    rules::ERROR_REASON,
                    "model-service-error must name the model-service stage",
                ));
            }
        }
        EndReason::InternalError => {
            let Some(error) = error else {
                return Err(fail(
                    rules::ERROR_REASON,
                    "internal-error requires an error",
                ));
            };
            if error.stage != Stage::Internal || error.code == Some(ErrorCode::RecordLockConflict) {
                return Err(fail(
                    rules::ERROR_REASON,
                    "internal-error must name the internal stage without the run-root lock code",
                ));
            }
        }
    }
    if let Some(error) = error {
        if let Some(code) = error.code {
            if !error.stage.codes().contains(&code) {
                return Err(fail(
                    rules::ERROR_REASON,
                    "error code is not allowed for its stage",
                ));
            }
        }
        if error.code == Some(ErrorCode::RecordLockConflict)
            && !(record.end_reason == EndReason::InputFailure && error.stage == Stage::Internal)
        {
            return Err(fail(
                rules::ERROR_REASON,
                "record-lock-conflict is only valid for an input-failure run-root lock",
            ));
        }
    }
    Ok(())
}

fn validate_matrix(record: &RunRecord) -> std::result::Result<(), RecordViolation> {
    match record.end_reason {
        EndReason::Submitted => {
            if record.candidate.is_none() || record.grading.is_none() {
                return Err(fail(
                    rules::END_MATRIX,
                    "submitted requires a candidate and grading",
                ));
            }
        }
        EndReason::EndedWithoutCandidate => {
            if record.candidate.is_some()
                || record.grading.is_some()
                || !matches!(
                    record.submission.absent_reason,
                    Some(AbsentReason::NoCommit | AbsentReason::EmptyDiff)
                )
            {
                return Err(fail(
                    rules::END_MATRIX,
                    "ended-without-candidate requires no candidate, grading or commit",
                ));
            }
        }
        EndReason::InputFailure => {
            let environment = &record.environment;
            if record.candidate.is_some()
                || record.grading.is_some()
                || record.cleanup.attempted
                || !record.requests.is_empty()
                || !record.tools.is_empty()
                || environment.image_id.is_some()
                || environment.image_platform.is_some()
                || environment.container_id.is_some()
                || environment.baseline_sha.is_some()
            {
                return Err(fail(
                    rules::INPUT_FAILURE,
                    "input-failure must be empty before any container or request",
                ));
            }
            if record.task.is_none()
                && (record.task_source.is_some()
                    || record.artifacts.task.is_some()
                    || record.artifacts.task_anchored.is_some())
            {
                return Err(fail(
                    rules::INPUT_FAILURE,
                    "an unreadable task has no source or task artifacts",
                ));
            }
        }
        EndReason::BudgetExhausted
        | EndReason::ToolEnvironmentFailure
        | EndReason::ModelServiceError
        | EndReason::InternalError => {
            if record.candidate.is_some() != record.grading.is_some() {
                return Err(fail(
                    rules::END_MATRIX,
                    "a candidate and its grading must appear together",
                ));
            }
        }
    }
    Ok(())
}

fn validate_cleanup(record: &RunRecord) -> std::result::Result<(), RecordViolation> {
    let cleanup = &record.cleanup;
    if record.environment.container_id.is_some() && !cleanup.attempted {
        return Err(fail(
            rules::CLEANUP,
            "a created container requires an attempted removal",
        ));
    }
    if !cleanup.attempted
        && (cleanup.container_removed.is_some()
            || cleanup.verified
            || record.environment.container_id.is_some())
    {
        return Err(fail(
            rules::CLEANUP,
            "an un-attempted cleanup cannot report removal facts",
        ));
    }
    if cleanup.verified != (cleanup.container_removed == Some(true)) {
        return Err(fail(
            rules::CLEANUP,
            "verified and containerRemoved must be true together",
        ));
    }
    if (cleanup.container_removed == Some(false) || !cleanup.verified) && record.warnings.is_empty()
    {
        return Err(fail(
            rules::CLEANUP,
            "unverified cleanup requires a warning",
        ));
    }
    Ok(())
}

fn validate_interrupt(record: &RunRecord) -> std::result::Result<(), RecordViolation> {
    for (position, tool) in record.tools.iter().enumerate() {
        let Some(interrupted) = tool.interrupted else {
            continue;
        };
        if interrupted == ToolInterrupt::ToolTimeout {
            continue;
        }
        if position + 1 != record.tools.len() {
            return Err(fail(rules::INTERRUPT, "an interrupted tool must be last"));
        }
        if record
            .requests
            .iter()
            .any(|request| request.index > tool.request_index)
        {
            return Err(fail(
                rules::INTERRUPT,
                "no request may follow an interrupted tool",
            ));
        }
        if record
            .tools
            .iter()
            .any(|other| other.seq > tool.seq && other.name == "commit" && other.ok)
        {
            return Err(fail(
                rules::INTERRUPT,
                "no successful commit may follow an interrupted tool",
            ));
        }
        if record
            .submission
            .commits
            .iter()
            .any(|commit| commit.tool_seq > tool.seq)
        {
            return Err(fail(
                rules::INTERRUPT,
                "no commit entry may follow an interrupted tool",
            ));
        }
        match interrupted {
            ToolInterrupt::StopUnconfirmed => {
                if record.end_reason != EndReason::ToolEnvironmentFailure
                    || record
                        .error
                        .as_ref()
                        .is_none_or(|error| error.stage != Stage::ToolEnvironment)
                {
                    return Err(fail(
                        rules::INTERRUPT,
                        "stop-unconfirmed requires tool-environment-failure",
                    ));
                }
            }
            ToolInterrupt::BudgetTimeout => {
                if record.usage.exhausted != Some(Exhausted::WallClock)
                    || record.end_reason != EndReason::BudgetExhausted
                {
                    return Err(fail(
                        rules::INTERRUPT,
                        "budget-timeout requires wall-clock budget exhaustion",
                    ));
                }
            }
            ToolInterrupt::ToolTimeout => {}
        }
    }
    Ok(())
}

fn validate_artifacts(record: &RunRecord) -> std::result::Result<(), RecordViolation> {
    if record.task.is_some()
        && (record.task_source.is_none()
            || record.artifacts.task.as_deref() != Some("task.json")
            || record.artifacts.task_anchored.as_deref() != Some("task.anchored.json"))
    {
        return Err(fail(
            rules::ARTIFACTS,
            "a parsed task requires its snapshots",
        ));
    }
    if record.candidate.is_some()
        != (record.artifacts.candidate.as_deref() == Some("candidate.patch"))
    {
        return Err(fail(
            rules::ARTIFACTS,
            "candidate and artifacts.candidate must agree",
        ));
    }
    if record.artifacts.config != "config.json" {
        return Err(fail(rules::ARTIFACTS, "config artifact is fixed"));
    }
    let grading_dir = record
        .grading
        .as_ref()
        .and_then(|grading| grading.record_dir.as_ref());
    if grading_dir.is_some() != record.artifacts.grading_record_dir.is_some() {
        return Err(fail(
            rules::ARTIFACTS,
            "a grading record directory requires artifacts.gradingRecordDir",
        ));
    }
    Ok(())
}

/// Rebuilds the canonical feedback digest from recorded tools.
pub fn canonical_feedback_digest(
    tools: &[ToolRecord],
    feedback: &[FeedbackItem],
) -> Option<String> {
    let mut lines = Vec::with_capacity(feedback.len());
    for item in feedback {
        let tool = tools.iter().find(|tool| tool.seq == item.tool_seq)?;
        let call_id = serde_json::to_string(&tool.call_id).ok()?;
        let content = serde_json::to_string(&tool.output).ok()?;
        lines.push(format!(
            "{{\"role\":\"tool\",\"tool_call_id\":{call_id},\"content\":{content}}}"
        ));
    }
    Some(digest::sha256_digest(lines.join("\n").as_bytes()))
}

fn verify_dir(record: &RunRecord, dir: &Path) -> std::result::Result<(), RecordViolation> {
    if dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        != Some(record.run_id.clone())
    {
        return Err(fail(rules::RUN_ID, "directory leaf differs from runId"));
    }
    let task_path = dir.join("task.json");
    let anchored_path = dir.join("task.anchored.json");
    match (&record.task_source, &record.task) {
        (None, None) => {
            if task_path.exists() || anchored_path.exists() {
                return Err(fail(
                    rules::TASK_SOURCE,
                    "an unknown task must not have a snapshot",
                ));
            }
        }
        (Some(source), Some(_)) => {
            let bytes = fs::read(&task_path).map_err(|error| {
                fail(
                    rules::TASK_SOURCE,
                    format!("cannot read {}: {error}", task_path.display()),
                )
            })?;
            if digest::sha256_digest(&bytes) != source.digest {
                return Err(fail(
                    rules::TASK_SOURCE,
                    "task.json digest differs from taskSource.digest",
                ));
            }
            let original = task::parse_task(&bytes)
                .map_err(|error| fail(rules::ANCHORED_TASK, error.message))?;
            let anchored_bytes = fs::read(&anchored_path).map_err(|error| {
                fail(
                    rules::ANCHORED_TASK,
                    format!("cannot read {}: {error}", anchored_path.display()),
                )
            })?;
            let anchored = task::parse_task(&anchored_bytes)
                .map_err(|error| fail(rules::ANCHORED_TASK, error.message))?;
            let base_dir = Path::new(&source.base_dir);
            if !anchored_task_matches(&original, &anchored, base_dir) {
                return Err(fail(
                    rules::ANCHORED_TASK,
                    "task.anchored.json differs beyond the three absolute anchors",
                ));
            }
            verify_anchored_paths(&anchored, dir)?;
        }
        _ => {
            return Err(fail(
                rules::TASK_SOURCE,
                "taskSource and task must both be present or both absent",
            ))
        }
    }

    let config_bytes = fs::read(dir.join("config.json"))
        .map_err(|error| fail(rules::CONFIG, format!("cannot read config.json: {error}")))?;
    let config: ResolvedConfig = serde_json::from_slice(&config_bytes)
        .map_err(|error| fail(rules::CONFIG, format!("config.json is invalid: {error}")))?;
    if config != record.config {
        return Err(fail(rules::CONFIG, "config.json differs from the record"));
    }

    if let Some(candidate) = &record.candidate {
        let path = dir.join(&candidate.path);
        let bytes = fs::read(&path).map_err(|error| {
            fail(
                rules::CANDIDATE,
                format!("cannot read {}: {error}", path.display()),
            )
        })?;
        if bytes.len() as u64 != candidate.bytes
            || digest::sha256_digest(&bytes) != candidate.sha256
        {
            return Err(fail(
                rules::CANDIDATE,
                "candidate.patch differs from its size or digest",
            ));
        }
    }

    if let Some(grading) = &record.grading {
        if grading.regradable {
            let Some(record_dir) = grading.record_dir.as_deref() else {
                return Err(fail(
                    rules::REGRADABLE,
                    "a regradable binding requires a record directory",
                ));
            };
            let (regradable, reason) = evaluate_regradable(Path::new(record_dir));
            if !regradable {
                return Err(fail(
                    rules::REGRADABLE,
                    format!("record directory is not regradable: {reason:?}"),
                ));
            }
        }
    }
    Ok(())
}

fn verify_anchored_paths(
    anchored: &task::TaskRecord,
    run_dir: &Path,
) -> std::result::Result<(), RecordViolation> {
    let paths = [
        ("problemStatement", &anchored.problem_statement),
        ("baseline.repository", &anchored.baseline.repository),
        ("grading.materialsDir", &anchored.grading.materials_dir),
    ];
    for (name, value) in paths {
        let path = Path::new(value);
        if !path.is_absolute() {
            return Err(fail(
                rules::ANCHORED_TASK,
                format!("{name} anchor must be absolute"),
            ));
        }
        let normalized = normalized_host_path(path);
        if normalized.starts_with(&normalized_host_path(run_dir)) {
            return Err(fail(
                rules::ANCHORED_TASK,
                format!("{name} anchor points inside the run directory"),
            ));
        }
    }
    if !Path::new(&anchored.problem_statement).is_file() {
        return Err(fail(
            rules::ANCHORED_TASK,
            "anchored problem statement is not a file",
        ));
    }
    if !Path::new(&anchored.grading.materials_dir).is_dir() {
        return Err(fail(
            rules::ANCHORED_TASK,
            "anchored materials directory is missing",
        ));
    }
    crate::gitrepo::verify_repository(Path::new(&anchored.baseline.repository))
        .map_err(|error| fail(rules::ANCHORED_TASK, error.message))?;
    Ok(())
}

fn normalized_host_path(path: &Path) -> String {
    let mut normalized = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized.to_string_lossy().replace('\\', "/")
}

fn host_paths_equal(left: &Path, right: &Path) -> bool {
    normalized_host_path(left).eq_ignore_ascii_case(&normalized_host_path(right))
}

/// Compares two task records under the anchor rules.
pub fn anchored_task_matches(
    original: &task::TaskRecord,
    anchored: &task::TaskRecord,
    base_dir: &Path,
) -> bool {
    let original_value = match serde_json::to_value(original) {
        Ok(value) => value,
        Err(_) => return false,
    };
    let anchored_value = match serde_json::to_value(anchored) {
        Ok(value) => value,
        Err(_) => return false,
    };
    let anchors = [
        (&original.problem_statement, &anchored.problem_statement),
        (&original.baseline.repository, &anchored.baseline.repository),
        (
            &original.grading.materials_dir,
            &anchored.grading.materials_dir,
        ),
    ];
    for (original_path, anchored_path) in anchors {
        let anchored_path = Path::new(anchored_path);
        if !anchored_path.is_absolute() {
            return false;
        }
        let resolved = task::resolve_against(base_dir, original_path);
        if !host_paths_equal(&resolved, anchored_path) {
            return false;
        }
    }
    let mut original_rest = original_value;
    let mut anchored_rest = anchored_value;
    remove_anchor(&mut original_rest, &["problemStatement"]);
    remove_anchor(&mut original_rest, &["baseline", "repository"]);
    remove_anchor(&mut original_rest, &["grading", "materialsDir"]);
    remove_anchor(&mut anchored_rest, &["problemStatement"]);
    remove_anchor(&mut anchored_rest, &["baseline", "repository"]);
    remove_anchor(&mut anchored_rest, &["grading", "materialsDir"]);
    original_rest == anchored_rest
}

fn remove_anchor(value: &mut Value, path: &[&str]) {
    if path.len() == 1 {
        if let Some(map) = value.as_object_mut() {
            map.remove(path[0]);
        }
        return;
    }
    if let Some(next) = value.get_mut(path[0]) {
        remove_anchor(next, &path[1..]);
    }
}

/// Assesses the Phase 01 regrade preconditions for one grade record.
pub fn evaluate_regradable(record_dir: &Path) -> (bool, Option<RegradableReason>) {
    let record_path = record_dir.join("record.json");
    if !record_path.is_file() {
        return (false, Some(RegradableReason::RecordMissing));
    }
    let parent = match crate::record::read_record(record_dir) {
        Ok(parent) => parent,
        Err(_) => return (false, Some(RegradableReason::RecordUnreadable)),
    };
    if parent.stage == Some(Stage::Internal)
        && parent.error.as_ref().and_then(|error| error.code) == Some(ErrorCode::RecordLockConflict)
    {
        return (false, Some(RegradableReason::RecordLockConflict));
    }
    if parent.schema_version != 1 {
        return (false, Some(RegradableReason::RecordUnreadable));
    }
    if record_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        != Some(parent.record_id.clone())
    {
        return (false, Some(RegradableReason::RecordIdMismatch));
    }
    let Some(source) = parent.task_source.clone() else {
        return (false, Some(RegradableReason::TaskSourceMissing));
    };
    if !source.is_absolute() || source.digest.is_none() || !Path::new(&source.base_dir).is_dir() {
        return (false, Some(RegradableReason::TaskSourceMissing));
    }
    let snapshot_path = record_dir.join("task.json");
    let bytes = match fs::read(&snapshot_path) {
        Ok(bytes) => bytes,
        Err(_) => return (false, Some(RegradableReason::SnapshotMissing)),
    };
    if Some(digest::sha256_digest(&bytes)) != source.digest {
        return (false, Some(RegradableReason::SnapshotDigestMismatch));
    }
    let parsed =
        match task::parse_task(&bytes).and_then(|task| task.validate_structure().map(|()| task)) {
            Ok(task) => task,
            Err(_) => return (false, Some(RegradableReason::SnapshotDigestMismatch)),
        };
    let snapshot = TaskSnapshot::from_task(&parsed);
    if parent
        .task
        .as_ref()
        .is_none_or(|recorded| !recorded.same_identity_as(&snapshot))
    {
        return (false, Some(RegradableReason::SnapshotMismatch));
    }
    let Some(candidate) = parent.candidate.clone() else {
        return (false, Some(RegradableReason::CandidateMissing));
    };
    if candidate.kind != crate::record::CandidateKind::Patch || !candidate.is_schema_valid() {
        return (false, Some(RegradableReason::CandidateMissing));
    }
    let artifact = match parent.artifacts.patch.as_deref() {
        Some(name) if !name.is_empty() => name,
        _ => return (false, Some(RegradableReason::CandidateMissing)),
    };
    let patch = match fs::read(record_dir.join(artifact)) {
        Ok(bytes) => bytes,
        Err(_) => return (false, Some(RegradableReason::CandidateMissing)),
    };
    if !candidate.matches_bytes(&patch) {
        return (false, Some(RegradableReason::CandidateMismatch));
    }
    (true, None)
}
