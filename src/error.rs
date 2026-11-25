//! Stage and error-code vocabulary for the grading pipeline.
//!
//! The kebab-case spellings follow
//! `specs/001-fixed-task-grading/data-model.md` §4.3 and
//! `specs/001-fixed-task-grading/contracts/cli.md`.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Pipeline stage recorded on a [`crate::record::GradeRecord`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Stage {
    TaskInput,
    PatchScope,
    PatchApply,
    Environment,
    GradingTimeout,
    GradingIncomplete,
    RegradeInput,
    Internal,
}

impl Stage {
    /// All stages in contract order.
    pub const ALL: [Stage; 8] = [
        Stage::TaskInput,
        Stage::PatchScope,
        Stage::PatchApply,
        Stage::Environment,
        Stage::GradingTimeout,
        Stage::GradingIncomplete,
        Stage::RegradeInput,
        Stage::Internal,
    ];

    /// Contract spelling, e.g. `"patch-scope"`.
    pub fn as_str(self) -> &'static str {
        ""
    }

    /// Parses a contract spelling, returning `None` for unknown values.
    pub fn from_slug(_value: &str) -> Option<Stage> {
        None
    }

    /// Error codes the contract allows for this stage, in contract order.
    pub fn codes(self) -> &'static [ErrorCode] {
        &[]
    }

    /// `true` for the stages that end a run as a phase error (exit code 2).
    ///
    /// `patch-scope` and `patch-apply` are candidate failures (exit code 1)
    /// and are therefore not phase errors.
    pub fn is_phase_error(self) -> bool {
        false
    }

    /// `true` for the candidate-failure stages `patch-scope` and `patch-apply`.
    pub fn is_patch_failure(self) -> bool {
        false
    }
}

impl fmt::Display for Stage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// `error.code` values defined by the contract.
///
/// Codes that belong to more than one stage (for example
/// `image-platform-mismatch`) appear once here; use [`ErrorCode::stages`] to
/// list every stage that accepts the code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ErrorCode {
    TaskParse,
    TaskSchema,
    TaskUnreadable,
    BaselineMissing,
    BaselineUnreachable,
    ImageMissing,
    ImagePlatformMismatch,
    TestsDigestMismatch,
    MaterialsMissing,
    AnchorInvalid,
    PathNotAllowed,
    PatchApplyFailed,
    DockerUnavailable,
    ImageUnavailable,
    ContainerStartFailed,
    ReadinessTimeout,
    MaterialsNotReadonly,
    MaterialsCopyFailed,
    BaselineCheckoutMismatch,
    Timeout,
    MissingCheck,
    DuplicateCheck,
    UnknownCheck,
    CheckOrderMismatch,
    MalformedResult,
    ResultReadTimeout,
    EntrypointNonzero,
    RecordUnreadable,
    RecordIdMismatch,
    TaskSourceMissing,
    SnapshotMissing,
    SnapshotDigestMismatch,
    SnapshotMismatch,
    CandidateMissing,
    CandidateMismatch,
    ExpectationMismatch,
    PathUnresolved,
    RecordLockConflict,
    Internal,
}

impl ErrorCode {
    /// Every unique error code, in contract order.
    pub const ALL: [ErrorCode; 39] = [
        ErrorCode::TaskParse,
        ErrorCode::TaskSchema,
        ErrorCode::TaskUnreadable,
        ErrorCode::BaselineMissing,
        ErrorCode::BaselineUnreachable,
        ErrorCode::ImageMissing,
        ErrorCode::ImagePlatformMismatch,
        ErrorCode::TestsDigestMismatch,
        ErrorCode::MaterialsMissing,
        ErrorCode::AnchorInvalid,
        ErrorCode::PathNotAllowed,
        ErrorCode::PatchApplyFailed,
        ErrorCode::DockerUnavailable,
        ErrorCode::ImageUnavailable,
        ErrorCode::ContainerStartFailed,
        ErrorCode::ReadinessTimeout,
        ErrorCode::MaterialsNotReadonly,
        ErrorCode::MaterialsCopyFailed,
        ErrorCode::BaselineCheckoutMismatch,
        ErrorCode::Timeout,
        ErrorCode::MissingCheck,
        ErrorCode::DuplicateCheck,
        ErrorCode::UnknownCheck,
        ErrorCode::CheckOrderMismatch,
        ErrorCode::MalformedResult,
        ErrorCode::ResultReadTimeout,
        ErrorCode::EntrypointNonzero,
        ErrorCode::RecordUnreadable,
        ErrorCode::RecordIdMismatch,
        ErrorCode::TaskSourceMissing,
        ErrorCode::SnapshotMissing,
        ErrorCode::SnapshotDigestMismatch,
        ErrorCode::SnapshotMismatch,
        ErrorCode::CandidateMissing,
        ErrorCode::CandidateMismatch,
        ErrorCode::ExpectationMismatch,
        ErrorCode::PathUnresolved,
        ErrorCode::RecordLockConflict,
        ErrorCode::Internal,
    ];

    /// Contract spelling, e.g. `"container-start-failed"`.
    pub fn as_str(self) -> &'static str {
        ""
    }

    /// Parses a contract spelling, returning `None` for unknown values.
    pub fn from_slug(_value: &str) -> Option<ErrorCode> {
        None
    }

    /// Stages that accept this code, in contract order.
    pub fn stages(self) -> &'static [Stage] {
        &[]
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A stage-scoped failure carrying the contract stage and optional error code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{stage}: {message}")]
pub struct StageError {
    pub stage: Stage,
    pub code: Option<ErrorCode>,
    pub message: String,
}

impl StageError {
    pub fn new(stage: Stage, code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            stage,
            code: Some(code),
            message: message.into(),
        }
    }

    pub fn without_code(stage: Stage, message: impl Into<String>) -> Self {
        Self {
            stage,
            code: None,
            message: message.into(),
        }
    }
}

/// Result type used across the crate.
pub type Result<T> = std::result::Result<T, StageError>;
