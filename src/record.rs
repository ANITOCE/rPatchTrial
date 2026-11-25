//! `GradeRecord` shape, cross-field validation and record-directory I/O.
//!
//! Shape follows `specs/001-fixed-task-grading/contracts/grade-record.schema.json`.
//! Rules that JSON Schema cannot express (cross-array checks, record-id leaf
//! matching) live here and are reported as [`RecordViolation`]s keyed by a
//! stable rule name from [`rules`].

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, Result, Stage, StageError};
use crate::task::{CheckKind, ExpectedCheck, TaskRecord};

/// Stable rule identifiers returned by [`GradeRecord::validate`].
///
/// Values are part of the test contract: do not rename them.
pub mod rules {
    pub const SCHEMA_VERSION: &str = "schema-version";
    pub const STAGE_ERROR: &str = "stage-error-consistency";
    pub const STAGE_OUTCOME: &str = "stage-outcome";
    pub const PASSED: &str = "passed-requirements";
    pub const FAILED: &str = "failed-requirements";
    pub const TASK_NULL: &str = "task-null";
    pub const CANDIDATE_NULL: &str = "candidate-null";
    pub const CHECKS_REQUIRED: &str = "checks-required";
    pub const CHECKS_DUPLICATE: &str = "checks-duplicate";
    pub const CHECKS_DUPLICATE_ID: &str = "checks-duplicate-id";
    pub const CHECK_EXECUTED_STATUS: &str = "check-executed-status";
    pub const CHECKS_CROSS_CHECK: &str = "checks-cross-check";
    pub const PARENT_RECORD_ID: &str = "parent-record-id";
    pub const STAGE_CONTAINER_FACTS: &str = "stage-container-facts";
    pub const CLEANUP_RESULT: &str = "cleanup-result";
    pub const CLEANUP_WARNING: &str = "cleanup-warning";
    pub const CANDIDATE_FIELDS: &str = "candidate-fields";
    pub const TASK_SOURCE_ABSOLUTE: &str = "task-source-absolute";
    pub const CREATED_AT: &str = "created-at-rfc3339";
    pub const TIMING: &str = "timing-rfc3339";
    pub const CONFIG_TIMEOUT: &str = "config-timeout";
    pub const ERROR_CODE_STAGE: &str = "error-code-stage";
    pub const TASK_SNAPSHOT: &str = "task-snapshot";
    pub const RECORD_ID_DIRECTORY: &str = "record-id-directory";
}

/// A validation failure with a stable rule name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordViolation {
    pub rule: &'static str,
    pub detail: String,
}

impl RecordViolation {
    pub fn new(rule: &'static str, detail: impl Into<String>) -> Self {
        Self {
            rule,
            detail: detail.into(),
        }
    }
}

impl fmt::Display for RecordViolation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.rule, self.detail)
    }
}

impl std::error::Error for RecordViolation {}

/// `kind` of a grade record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordKind {
    Grade,
    Regrade,
}

/// `outcome` of a grade record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Passed,
    Failed,
    Error,
}

/// Per-check status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Pass,
    Fail,
}

/// Absolute anchor for the task file a record was graded from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskSource {
    pub file: String,
    pub base_dir: String,
    pub digest: Option<String>,
}

/// Task identity snapshot stored next to `record.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskSnapshot {
    pub task_id: String,
    pub task_version: String,
    pub baseline_commit: String,
    pub image_reference: String,
    pub image_digest: String,
    pub image_platform: String,
    pub tests_digest: String,
}

/// `kind` of a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CandidateKind {
    Patch,
    Baseline,
}

/// Candidate provenance stored on the record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Candidate {
    pub kind: CandidateKind,
    pub file_name: Option<String>,
    pub sha256: Option<String>,
    pub bytes: Option<u64>,
}

/// One `checks[]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckResult {
    pub id: String,
    pub kind: CheckKind,
    pub executed: bool,
    pub status: Option<CheckStatus>,
    pub detail: Option<String>,
}

/// `error` object; `stage` always mirrors the top-level stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecordError {
    pub stage: Stage,
    pub code: Option<ErrorCode>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Timing {
    pub started_at: String,
    pub finished_at: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EnvironmentFacts {
    pub host_os: String,
    pub docker_context: Option<String>,
    pub docker_server_version: Option<String>,
    pub image_id: Option<String>,
    pub image_platform: Option<String>,
    pub baseline_sha: Option<String>,
    pub container_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Config {
    pub timeout_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Cleanup {
    pub attempted: bool,
    pub container_removed: Option<bool>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Artifacts {
    pub dir: String,
    pub patch: Option<String>,
    pub results: Option<String>,
    pub stdout: Option<String>,
    pub stderr: Option<String>,
}

/// One `runs/<recordId>/record.json`.
///
/// Optional fields serialize as JSON `null`; the schema requires every key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GradeRecord {
    pub schema_version: u32,
    pub record_id: String,
    pub kind: RecordKind,
    pub created_at: String,
    pub task_source: Option<TaskSource>,
    pub task: Option<TaskSnapshot>,
    pub candidate: Option<Candidate>,
    pub outcome: Outcome,
    pub stage: Option<Stage>,
    pub checks: Vec<CheckResult>,
    pub error: Option<RecordError>,
    pub timing: Timing,
    pub environment: EnvironmentFacts,
    pub config: Config,
    pub cleanup: Cleanup,
    pub artifacts: Artifacts,
    pub warnings: Vec<String>,
    pub parent_record_id: Option<String>,
}

impl TaskSnapshot {
    /// Copies the seven identity fields out of a task.
    pub fn from_task(task: &TaskRecord) -> Self {
        Self {
            task_id: task.task_id.clone(),
            task_version: task.task_version.clone(),
            baseline_commit: task.baseline.commit.clone(),
            image_reference: task.image.reference.clone(),
            image_digest: task.image.digest.clone(),
            image_platform: task.image.platform.clone(),
            tests_digest: task.grading.tests_digest.clone(),
        }
    }
}

impl Candidate {
    /// `kind: baseline` candidate with all patch fields null.
    pub fn baseline() -> Self {
        Self {
            kind: CandidateKind::Baseline,
            file_name: None,
            sha256: None,
            bytes: None,
        }
    }

    /// `kind: patch` candidate.
    pub fn patch(file_name: impl Into<String>, sha256: impl Into<String>, bytes: u64) -> Self {
        Self {
            kind: CandidateKind::Patch,
            file_name: Some(file_name.into()),
            sha256: Some(sha256.into()),
            bytes: Some(bytes),
        }
    }
}

impl CheckResult {
    /// A not-yet-executed check (`executed=false`, `status=null`).
    pub fn not_executed(id: impl Into<String>, kind: CheckKind) -> Self {
        Self {
            id: id.into(),
            kind,
            executed: false,
            status: None,
            detail: None,
        }
    }

    /// An executed check with a pass/fail status.
    pub fn executed(id: impl Into<String>, kind: CheckKind, status: CheckStatus) -> Self {
        Self {
            id: id.into(),
            kind,
            executed: true,
            status: Some(status),
            detail: None,
        }
    }
}

impl Timing {
    pub fn between(
        started_at: impl Into<String>,
        finished_at: impl Into<String>,
        duration_ms: u64,
    ) -> Self {
        Self {
            started_at: started_at.into(),
            finished_at: finished_at.into(),
            duration_ms,
        }
    }
}

impl EnvironmentFacts {
    /// Host OS filled in; Docker, baseline and container facts unknown.
    pub fn host_only() -> Self {
        Self {
            host_os: std::env::consts::OS.to_string(),
            docker_context: None,
            docker_server_version: None,
            image_id: None,
            image_platform: None,
            baseline_sha: None,
            container_id: None,
        }
    }
}

impl Config {
    pub fn seconds(timeout_seconds: u64) -> Self {
        Self {
            timeout_seconds: Some(timeout_seconds),
        }
    }

    pub fn unresolved() -> Self {
        Self {
            timeout_seconds: None,
        }
    }
}

impl Cleanup {
    pub fn not_attempted() -> Self {
        Self {
            attempted: false,
            container_removed: None,
            message: None,
        }
    }

    pub fn removed() -> Self {
        Self {
            attempted: true,
            container_removed: Some(true),
            message: None,
        }
    }
}

impl Artifacts {
    /// Artifacts relative to the record directory; `"."` means the directory itself.
    pub fn at(dir: impl Into<String>) -> Self {
        Self {
            dir: dir.into(),
            patch: None,
            results: None,
            stdout: None,
            stderr: None,
        }
    }
}

impl GradeRecord {
    /// Schema-equivalent structural validation plus the cross-field rules the
    /// JSON Schema expresses conditionally.
    ///
    /// Rule order (stable, first violation wins):
    /// 1. `schema-version`
    /// 2. `created-at-rfc3339`, `timing-rfc3339`
    /// 3. `stage-error-consistency` (stage/error both null or both set, same stage)
    /// 4. `stage-outcome` (patch stages ⇒ failed; phase-error stages ⇒ error)
    /// 5. `passed-requirements`, `failed-requirements`
    /// 6. `check-executed-status`
    /// 7. `checks-duplicate`, `checks-duplicate-id`
    /// 8. `task-null`, `candidate-null`, `checks-required`
    /// 9. `parent-record-id`
    /// 10. `stage-container-facts`
    /// 11. `cleanup-result`, `cleanup-warning`
    /// 12. `candidate-fields`
    /// 13. `task-source-absolute`
    /// 14. `config-timeout`
    /// 15. `error-code-stage`
    pub fn validate(&self) -> std::result::Result<(), RecordViolation> {
        Ok(())
    }

    /// Cross-checks `checks` against the task's `expectedChecks` and verifies
    /// `task` equals [`TaskSnapshot::from_task`].
    ///
    /// Rules: `task-snapshot`, `checks-cross-check`, `checks-duplicate-id`.
    pub fn validate_against_task(
        &self,
        _task: &TaskRecord,
    ) -> std::result::Result<(), RecordViolation> {
        Ok(())
    }

    /// Verifies the record directory leaf equals `recordId` (`record-id-directory`).
    pub fn verify_dir(&self, _dir: &Path) -> std::result::Result<(), RecordViolation> {
        Ok(())
    }

    /// Pretty JSON with every key present (nulls included) and a trailing newline.
    pub fn to_json_pretty(&self) -> Result<String> {
        Err(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            "record serialization is not implemented",
        ))
    }

    /// Parses `record.json` bytes.
    ///
    /// Failure maps to `regrade-input` / `record-unreadable`.
    pub fn from_json_bytes(_bytes: &[u8]) -> Result<GradeRecord> {
        Err(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            "record parsing is not implemented",
        ))
    }
}

/// Canonical record path `<records_root>/<record_id>`.
pub fn record_dir(records_root: &Path, record_id: &str) -> PathBuf {
    records_root.join(record_id)
}

/// Cross-checks `checks` against `expected` in count, id, order and kind.
pub fn validate_checks(
    _checks: &[CheckResult],
    _expected: &[ExpectedCheck],
) -> std::result::Result<(), RecordViolation> {
    Ok(())
}

/// Writes `record.json` into `dir`, creating it if needed.
///
/// The write must be atomic (temporary file + rename) so half-written records
/// are never mistaken for valid ones. Failure maps to `internal` / `internal`
/// (the CLI turns that into exit code 70).
pub fn write_record(_dir: &Path, _record: &GradeRecord) -> Result<()> {
    Err(StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "record writing is not implemented",
    ))
}

/// Reads `<dir>/record.json`.
///
/// Unreadable or malformed records map to `regrade-input` / `record-unreadable`.
pub fn read_record(_dir: &Path) -> Result<GradeRecord> {
    Err(StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "record reading is not implemented",
    ))
}
