//! `GradeRecord` shape, cross-field validation and record-directory I/O.
//!
//! Shape follows `specs/001-fixed-task-grading/contracts/grade-record.schema.json`.
//! Rules that JSON Schema cannot express (cross-array checks, record-id leaf
//! matching) live here and are reported as [`RecordViolation`]s keyed by a
//! stable rule name from [`rules`].

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::digest;
use crate::error::{ErrorCode, Result, Stage, StageError};
use crate::ids;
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

impl TaskSource {
    /// Both the task file and the base directory are absolute.
    pub fn is_absolute(&self) -> bool {
        Path::new(&self.file).is_absolute() && Path::new(&self.base_dir).is_absolute()
    }
}

impl TaskSnapshot {
    /// The six identity fields regrade compares.
    ///
    /// `imageReference` is excluded: the image digest pins the identity and the
    /// reference is only a lookup hint, matching `data-model.md` §6.
    pub fn same_identity_as(&self, other: &TaskSnapshot) -> bool {
        self.task_id == other.task_id
            && self.task_version == other.task_version
            && self.baseline_commit == other.baseline_commit
            && self.image_digest == other.image_digest
            && self.image_platform == other.image_platform
            && self.tests_digest == other.tests_digest
    }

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

    /// `kind: patch` whose recorded size and SHA-256 match `bytes`.
    pub fn matches_bytes(&self, bytes: &[u8]) -> bool {
        match (self.sha256.as_deref(), self.bytes) {
            (Some(sha256), Some(size)) => {
                size == bytes.len() as u64 && sha256 == digest::sha256_digest(bytes)
            }
            _ => false,
        }
    }

    /// `kind: baseline` with every patch field null.
    pub fn is_baseline_without_patch(&self) -> bool {
        self.kind == CandidateKind::Baseline
            && self.file_name.is_none()
            && self.sha256.is_none()
            && self.bytes.is_none()
    }

    /// `true` when the candidate satisfies the Schema's per-kind field rules.
    ///
    /// `baseline` requires all patch fields to be null; `patch` requires a
    /// non-empty `fileName`, a `sha256:` digest and a recorded size.
    pub fn is_schema_valid(&self) -> bool {
        match self.kind {
            CandidateKind::Baseline => self.is_baseline_without_patch(),
            CandidateKind::Patch => {
                self.file_name
                    .as_deref()
                    .is_some_and(|file_name| !file_name.is_empty())
                    && self.sha256.as_deref().is_some_and(digest::is_digest)
                    && self.bytes.is_some()
            }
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
        if self.schema_version != 1 {
            return Err(RecordViolation::new(
                rules::SCHEMA_VERSION,
                format!("schemaVersion must be 1, found {}", self.schema_version),
            ));
        }
        if !ids::is_rfc3339_utc(&self.created_at) {
            return Err(RecordViolation::new(
                rules::CREATED_AT,
                format!("createdAt {:?} is not RFC 3339 UTC", self.created_at),
            ));
        }
        if !ids::is_rfc3339_utc(&self.timing.started_at)
            || !ids::is_rfc3339_utc(&self.timing.finished_at)
        {
            return Err(RecordViolation::new(
                rules::TIMING,
                "timing.startedAt and timing.finishedAt must be RFC 3339 UTC",
            ));
        }
        match (&self.stage, &self.error) {
            (None, None) => {}
            (Some(stage), Some(error)) if error.stage == *stage => {}
            _ => {
                return Err(RecordViolation::new(
                    rules::STAGE_ERROR,
                    "stage and error must be present together with the same stage",
                ))
            }
        }
        if let Some(stage) = self.stage {
            if stage.is_patch_failure() {
                if self.outcome != Outcome::Failed {
                    return Err(RecordViolation::new(
                        rules::STAGE_OUTCOME,
                        format!("{stage} must have outcome failed"),
                    ));
                }
            } else if self.outcome != Outcome::Error {
                return Err(RecordViolation::new(
                    rules::STAGE_OUTCOME,
                    format!("{stage} must have outcome error"),
                ));
            }
        } else if self.outcome == Outcome::Error {
            return Err(RecordViolation::new(
                rules::STAGE_OUTCOME,
                "outcome error requires a stage",
            ));
        }

        if self.outcome == Outcome::Passed {
            let all_passed = !self.checks.is_empty()
                && self
                    .checks
                    .iter()
                    .all(|check| check.executed && check.status == Some(CheckStatus::Pass));
            if !all_passed {
                return Err(RecordViolation::new(
                    rules::PASSED,
                    "passed requires every check executed and passing",
                ));
            }
        }
        if self.outcome == Outcome::Failed && self.stage.is_none() {
            let executed_failure = !self.checks.is_empty()
                && self.checks.iter().all(|check| check.executed)
                && self
                    .checks
                    .iter()
                    .any(|check| check.status == Some(CheckStatus::Fail));
            if !executed_failure {
                return Err(RecordViolation::new(
                    rules::FAILED,
                    "failed requires every check executed with at least one failure",
                ));
            }
        }
        if self
            .checks
            .iter()
            .any(|check| check.executed != check.status.is_some())
        {
            return Err(RecordViolation::new(
                rules::CHECK_EXECUTED_STATUS,
                "executed checks need a status and unexecuted checks need status null",
            ));
        }
        if self
            .checks
            .iter()
            .enumerate()
            .any(|(index, check)| self.checks[..index].contains(check))
        {
            return Err(RecordViolation::new(
                rules::CHECKS_DUPLICATE,
                "checks must not contain identical entries",
            ));
        }
        let mut ids_seen = HashSet::new();
        for check in &self.checks {
            if !ids_seen.insert(check.id.as_str()) {
                return Err(RecordViolation::new(
                    rules::CHECKS_DUPLICATE_ID,
                    format!("checks contain id {:?} more than once", check.id),
                ));
            }
        }

        let early_stage = matches!(
            self.stage,
            Some(Stage::TaskInput | Stage::RegradeInput | Stage::Internal)
        );
        if self.task.is_none()
            && (!early_stage || self.outcome != Outcome::Error || !self.checks.is_empty())
        {
            return Err(RecordViolation::new(
                rules::TASK_NULL,
                "task null is limited to early input/internal errors with no checks",
            ));
        }
        if self.candidate.is_none() && (!early_stage || self.outcome != Outcome::Error) {
            return Err(RecordViolation::new(
                rules::CANDIDATE_NULL,
                "candidate null is limited to early input/internal errors",
            ));
        }
        if self.task.is_some() && self.checks.is_empty() {
            let code = self.error.as_ref().and_then(|error| error.code);
            let empty_allowed = self.stage == Some(Stage::GradingIncomplete)
                && matches!(
                    code,
                    Some(ErrorCode::ResultReadTimeout | ErrorCode::EntrypointNonzero)
                );
            if !empty_allowed {
                return Err(RecordViolation::new(
                    rules::CHECKS_REQUIRED,
                    "parsed tasks require at least one check result",
                ));
            }
        }

        match self.kind {
            RecordKind::Grade => {
                if self.parent_record_id.is_some() {
                    return Err(RecordViolation::new(
                        rules::PARENT_RECORD_ID,
                        "grade records must not have a parentRecordId",
                    ));
                }
            }
            RecordKind::Regrade => match &self.parent_record_id {
                None => {
                    if self.stage != Some(Stage::RegradeInput) {
                        return Err(RecordViolation::new(
                            rules::PARENT_RECORD_ID,
                            "regrade records require a parentRecordId outside regrade-input",
                        ));
                    }
                }
                Some(parent) if parent.is_empty() => {
                    return Err(RecordViolation::new(
                        rules::PARENT_RECORD_ID,
                        "parentRecordId must not be empty",
                    ));
                }
                Some(_) => {}
            },
        }

        if matches!(
            self.stage,
            Some(Stage::TaskInput | Stage::RegradeInput | Stage::PatchScope)
        ) {
            let environment = &self.environment;
            let has_container_facts = environment.docker_context.is_some()
                || environment.docker_server_version.is_some()
                || environment.image_id.is_some()
                || environment.image_platform.is_some()
                || environment.baseline_sha.is_some()
                || environment.container_id.is_some();
            if has_container_facts {
                return Err(RecordViolation::new(
                    rules::STAGE_CONTAINER_FACTS,
                    "Docker, baseline and container facts must be null before container creation",
                ));
            }
        }

        if self.cleanup.attempted {
            if self.cleanup.container_removed.is_none() {
                return Err(RecordViolation::new(
                    rules::CLEANUP_RESULT,
                    "attempted cleanup requires a boolean containerRemoved",
                ));
            }
        } else if self.cleanup.container_removed.is_some() {
            return Err(RecordViolation::new(
                rules::CLEANUP_RESULT,
                "cleanup.containerRemoved must be null when cleanup was not attempted",
            ));
        }
        if self.cleanup.container_removed == Some(false) && self.warnings.is_empty() {
            return Err(RecordViolation::new(
                rules::CLEANUP_WARNING,
                "failed container removal requires at least one warning",
            ));
        }

        if let Some(candidate) = &self.candidate {
            if !candidate.is_schema_valid() {
                return Err(RecordViolation::new(
                    rules::CANDIDATE_FIELDS,
                    match candidate.kind {
                        CandidateKind::Baseline => {
                            "baseline candidates must have null patch fields"
                        }
                        CandidateKind::Patch => {
                            "patch candidates require fileName, sha256 and bytes"
                        }
                    },
                ));
            }
        }

        if let Some(source) = &self.task_source {
            if !Path::new(&source.file).is_absolute() || !Path::new(&source.base_dir).is_absolute()
            {
                return Err(RecordViolation::new(
                    rules::TASK_SOURCE_ABSOLUTE,
                    "taskSource.file and taskSource.baseDir must be absolute",
                ));
            }
        }

        let config_may_be_null = matches!(
            self.stage,
            Some(Stage::TaskInput | Stage::RegradeInput | Stage::PatchScope | Stage::Internal)
        );
        if !config_may_be_null && self.config.timeout_seconds.is_none() {
            return Err(RecordViolation::new(
                rules::CONFIG_TIMEOUT,
                "config.timeoutSeconds is required for this stage",
            ));
        }

        if let (Some(stage), Some(error)) = (self.stage, &self.error) {
            if let Some(code) = error.code {
                if !stage.codes().contains(&code) {
                    return Err(RecordViolation::new(
                        rules::ERROR_CODE_STAGE,
                        format!("{code} is not a valid code for {stage}"),
                    ));
                }
            }
        }

        Ok(())
    }

    /// Cross-checks `checks` against the task's `expectedChecks` and verifies
    /// `task` equals [`TaskSnapshot::from_task`].
    ///
    /// Rules: `task-snapshot`, `checks-cross-check`, `checks-duplicate-id`.
    pub fn validate_against_task(
        &self,
        task: &TaskRecord,
    ) -> std::result::Result<(), RecordViolation> {
        let expected = TaskSnapshot::from_task(task);
        if self.task.as_ref() != Some(&expected) {
            return Err(RecordViolation::new(
                rules::TASK_SNAPSHOT,
                "task snapshot does not match the task record",
            ));
        }
        validate_checks(&self.checks, &task.expected_checks)
    }

    /// Verifies the record directory leaf equals `recordId` (`record-id-directory`).
    pub fn verify_dir(&self, dir: &Path) -> std::result::Result<(), RecordViolation> {
        let leaf = dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        if leaf.as_deref() != Some(self.record_id.as_str()) {
            return Err(RecordViolation::new(
                rules::RECORD_ID_DIRECTORY,
                format!(
                    "record directory leaf {:?} does not match recordId {:?}",
                    leaf, self.record_id
                ),
            ));
        }
        Ok(())
    }

    /// Pretty JSON with every key present (nulls included) and a trailing newline.
    pub fn to_json_pretty(&self) -> Result<String> {
        let mut json = serde_json::to_string_pretty(self).map_err(|error| {
            StageError::new(
                Stage::Internal,
                ErrorCode::Internal,
                format!("cannot serialize record: {error}"),
            )
        })?;
        json.push('\n');
        Ok(json)
    }

    /// Parses `record.json` bytes.
    ///
    /// Failure maps to `regrade-input` / `record-unreadable`.
    pub fn from_json_bytes(bytes: &[u8]) -> Result<GradeRecord> {
        serde_json::from_slice(bytes).map_err(|error| {
            StageError::new(
                Stage::RegradeInput,
                ErrorCode::RecordUnreadable,
                format!("record.json is not a valid grade record: {error}"),
            )
        })
    }
}

/// Canonical record path `<records_root>/<record_id>`.
pub fn record_dir(records_root: &Path, record_id: &str) -> PathBuf {
    records_root.join(record_id)
}

/// Cross-checks `checks` against `expected` in count, id, order and kind.
pub fn validate_checks(
    checks: &[CheckResult],
    expected: &[ExpectedCheck],
) -> std::result::Result<(), RecordViolation> {
    if checks.len() != expected.len() {
        return Err(RecordViolation::new(
            rules::CHECKS_CROSS_CHECK,
            format!(
                "checks has {} entries but expectedChecks has {}",
                checks.len(),
                expected.len()
            ),
        ));
    }
    for (index, (check, expected)) in checks.iter().zip(expected).enumerate() {
        if check.id != expected.id || check.kind != expected.kind {
            return Err(RecordViolation::new(
                rules::CHECKS_CROSS_CHECK,
                format!(
                    "checks[{index}] ({}, {:?}) does not match expected ({}, {:?})",
                    check.id, check.kind, expected.id, expected.kind
                ),
            ));
        }
    }
    let mut ids_seen = HashSet::new();
    for check in checks {
        if !ids_seen.insert(check.id.as_str()) {
            return Err(RecordViolation::new(
                rules::CHECKS_DUPLICATE_ID,
                format!("checks contain id {:?} more than once", check.id),
            ));
        }
    }
    Ok(())
}

/// Writes `record.json` into `dir`, creating it if needed.
///
/// The write must be atomic (temporary file + rename) so half-written records
/// are never mistaken for valid ones. Failure maps to `internal` / `internal`
/// (the CLI turns that into exit code 70).
pub fn write_record(dir: &Path, record: &GradeRecord) -> Result<()> {
    fs::create_dir_all(dir).map_err(|error| {
        StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("cannot create record directory {}: {error}", dir.display()),
        )
    })?;
    let json = record.to_json_pretty()?;
    let temporary = dir.join(format!(".record.json.{}.tmp", std::process::id()));
    let destination = dir.join("record.json");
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

/// Reads `<dir>/record.json`.
///
/// Unreadable or malformed records map to `regrade-input` / `record-unreadable`.
pub fn read_record(dir: &Path) -> Result<GradeRecord> {
    let path = dir.join("record.json");
    let bytes = fs::read(&path).map_err(|error| {
        StageError::new(
            Stage::RegradeInput,
            ErrorCode::RecordUnreadable,
            format!("cannot read {}: {error}", path.display()),
        )
    })?;
    GradeRecord::from_json_bytes(&bytes)
}

/// Exclusive lock on one record directory.
///
/// The lock is a `.lock` file created with `create_new`; a second writer
/// observes [`ErrorCode::RecordLockConflict`]. Dropping the guard removes the
/// lock file so a completed record can be regraded later.
#[derive(Debug)]
pub struct RecordDirLock {
    path: PathBuf,
}

impl Drop for RecordDirLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Takes the exclusive lock for `dir`, creating the directory if needed.
pub fn lock_record_dir(dir: &Path) -> Result<RecordDirLock> {
    fs::create_dir_all(dir).map_err(|error| {
        StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("cannot create record directory {}: {error}", dir.display()),
        )
    })?;
    let path = dir.join(".lock");
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut file) => {
            let _ = writeln!(file, "pid={}", std::process::id());
            Ok(RecordDirLock { path })
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Err(StageError::new(
            Stage::Internal,
            ErrorCode::RecordLockConflict,
            format!("record directory {} is locked", dir.display()),
        )),
        Err(error) => Err(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("cannot lock record directory {}: {error}", dir.display()),
        )),
    }
}
