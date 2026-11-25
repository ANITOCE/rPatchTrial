//! Grading orchestration and check-result alignment.
//!
//! `grade` runs the full pipeline; [`align_results`] performs the cross-checks
//! between the grader's result file and the task's `expectedChecks`.

use std::path::PathBuf;

use crate::docker::ContainerRunner;
use crate::error::{ErrorCode, Result, Stage, StageError};
use crate::record::{CheckResult, CheckStatus, GradeRecord};
use crate::task::{CheckKind, ExpectedCheck};

/// Default records root when `--records-dir` is omitted.
pub const DEFAULT_RECORDS_DIR: &str = "runs";

/// Candidate selection for `grade`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CandidateInput {
    /// `--baseline`, or a blank patch file.
    Baseline,
    /// `--candidate <patch-file>` with non-blank content.
    Patch(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GradeRequest {
    pub task_file: PathBuf,
    pub candidate: CandidateInput,
    pub records_dir: PathBuf,
    pub timeout_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GradeOutcome {
    pub record: GradeRecord,
    pub record_dir: PathBuf,
    pub exit_code: i32,
}

/// Runs one grade end to end.
///
/// Every exit path writes a record except the fatal record-write failure that
/// maps to exit code 70.
pub fn grade(_request: &GradeRequest, _runner: &dyn ContainerRunner) -> Result<GradeOutcome> {
    Err(StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "grading orchestration is not implemented",
    ))
}

/// One parsed line of the grader's result file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawCheckResult {
    pub id: String,
    /// `None` when the status token is unknown (`malformed-result`).
    pub status: Option<CheckStatus>,
    pub detail: Option<String>,
}

/// Parsed JSONL result file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedResults {
    /// Rows read before any failure, in file order.
    pub rows: Vec<RawCheckResult>,
    /// `grading-incomplete` / `malformed-result` when a line could not be parsed.
    pub failure: Option<StageError>,
}

/// Parses the JSONL result file.
///
/// Blank lines are ignored. Invalid JSON or a missing `id` stops parsing and
/// sets `failure` to `grading-incomplete` / `malformed-result`.
pub fn parse_results(_bytes: &[u8]) -> ParsedResults {
    ParsedResults {
        rows: Vec::new(),
        failure: Some(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            "result parsing is not implemented",
        )),
    }
}

/// Aligned checks plus the first inconsistency found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alignment {
    /// One entry per expected check, in expected order.
    pub checks: Vec<CheckResult>,
    /// `grading-incomplete` failure, if any.
    pub failure: Option<StageError>,
}

/// Aligns parsed results with `expected`.
///
/// - Unknown id → `grading-incomplete` / `unknown-check`
/// - Repeated id → `grading-incomplete` / `duplicate-check`
/// - Missing id → `grading-incomplete` / `missing-check`
/// - Different order → `grading-incomplete` / `check-order-mismatch`
/// - Unknown status → `grading-incomplete` / `malformed-result`
///
/// The returned checks always follow `expected` order, with `kind` copied from
/// the task (duplicate/unknown/order failures may return partially aligned
/// results so the record can keep executed checks).
pub fn align_results(expected: &[ExpectedCheck], _actual: &[RawCheckResult]) -> Alignment {
    Alignment {
        checks: unexecuted_checks(expected),
        failure: Some(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            "result alignment is not implemented",
        )),
    }
}

/// Convenience: builds a not-executed check list from `expected`.
pub fn unexecuted_checks(expected: &[ExpectedCheck]) -> Vec<CheckResult> {
    expected
        .iter()
        .map(|check| CheckResult::not_executed(check.id.clone(), check.kind))
        .collect()
}

/// Convenience: the check kind for an expected id.
pub fn expected_kind(expected: &[ExpectedCheck], id: &str) -> Option<CheckKind> {
    expected
        .iter()
        .find(|check| check.id == id)
        .map(|check| check.kind)
}
