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
    AgentInput,
    TaskInput,
    PatchScope,
    PatchApply,
    ModelService,
    ToolEnvironment,
    Environment,
    GradingTimeout,
    GradingIncomplete,
    RegradeInput,
    Internal,
}

impl Stage {
    /// All stages in contract order.
    pub const ALL: [Stage; 11] = [
        Stage::AgentInput,
        Stage::TaskInput,
        Stage::PatchScope,
        Stage::PatchApply,
        Stage::ModelService,
        Stage::ToolEnvironment,
        Stage::Environment,
        Stage::GradingTimeout,
        Stage::GradingIncomplete,
        Stage::RegradeInput,
        Stage::Internal,
    ];

    /// Contract spelling, e.g. `"patch-scope"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Stage::AgentInput => "agent-input",
            Stage::TaskInput => "task-input",
            Stage::PatchScope => "patch-scope",
            Stage::PatchApply => "patch-apply",
            Stage::ModelService => "model-service",
            Stage::ToolEnvironment => "tool-environment",
            Stage::Environment => "environment",
            Stage::GradingTimeout => "grading-timeout",
            Stage::GradingIncomplete => "grading-incomplete",
            Stage::RegradeInput => "regrade-input",
            Stage::Internal => "internal",
        }
    }

    /// Parses a contract spelling, returning `None` for unknown values.
    pub fn from_slug(value: &str) -> Option<Stage> {
        Stage::ALL.into_iter().find(|stage| stage.as_str() == value)
    }

    /// Error codes the contract allows for this stage, in contract order.
    pub fn codes(self) -> &'static [ErrorCode] {
        match self {
            Stage::AgentInput => AGENT_INPUT_CODES,
            Stage::TaskInput => TASK_INPUT_CODES,
            Stage::PatchScope => PATCH_SCOPE_CODES,
            Stage::PatchApply => PATCH_APPLY_CODES,
            Stage::ModelService => MODEL_SERVICE_CODES,
            Stage::ToolEnvironment => TOOL_ENVIRONMENT_CODES,
            Stage::Environment => ENVIRONMENT_CODES,
            Stage::GradingTimeout => GRADING_TIMEOUT_CODES,
            Stage::GradingIncomplete => GRADING_INCOMPLETE_CODES,
            Stage::RegradeInput => REGRADE_INPUT_CODES,
            Stage::Internal => INTERNAL_CODES,
        }
    }

    /// `true` for the stages that end a run as a phase error (exit code 2).
    ///
    /// `patch-scope` and `patch-apply` are candidate failures (exit code 1)
    /// and are therefore not phase errors.
    pub fn is_phase_error(self) -> bool {
        !self.is_patch_failure()
    }

    /// `true` for the candidate-failure stages `patch-scope` and `patch-apply`.
    pub fn is_patch_failure(self) -> bool {
        matches!(self, Stage::PatchScope | Stage::PatchApply)
    }
}

const AGENT_INPUT_CODES: &[ErrorCode] = &[ErrorCode::RunConfigParse, ErrorCode::RunConfigSchema];

const MODEL_SERVICE_CODES: &[ErrorCode] = &[
    ErrorCode::ModelUnavailable,
    ErrorCode::ModelAuth,
    ErrorCode::ModelQuota,
    ErrorCode::ModelRateLimited,
    ErrorCode::ModelResponse,
];

const TOOL_ENVIRONMENT_CODES: &[ErrorCode] = &[ErrorCode::ToolEnvironment];

const TASK_INPUT_CODES: &[ErrorCode] = &[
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
];

const PATCH_SCOPE_CODES: &[ErrorCode] = &[ErrorCode::PathNotAllowed];

const PATCH_APPLY_CODES: &[ErrorCode] = &[ErrorCode::PatchApplyFailed];

const ENVIRONMENT_CODES: &[ErrorCode] = &[
    ErrorCode::DockerUnavailable,
    ErrorCode::ImageUnavailable,
    ErrorCode::ImagePlatformMismatch,
    ErrorCode::ContainerStartFailed,
    ErrorCode::ReadinessTimeout,
    ErrorCode::MaterialsNotReadonly,
    ErrorCode::MaterialsCopyFailed,
    ErrorCode::BaselineCheckoutMismatch,
];

const GRADING_TIMEOUT_CODES: &[ErrorCode] = &[ErrorCode::Timeout];

const GRADING_INCOMPLETE_CODES: &[ErrorCode] = &[
    ErrorCode::MissingCheck,
    ErrorCode::DuplicateCheck,
    ErrorCode::UnknownCheck,
    ErrorCode::CheckOrderMismatch,
    ErrorCode::MalformedResult,
    ErrorCode::ResultReadTimeout,
    ErrorCode::EntrypointNonzero,
];

const REGRADE_INPUT_CODES: &[ErrorCode] = &[
    ErrorCode::RecordUnreadable,
    ErrorCode::RecordIdMismatch,
    ErrorCode::TaskSourceMissing,
    ErrorCode::SnapshotMissing,
    ErrorCode::SnapshotDigestMismatch,
    ErrorCode::SnapshotMismatch,
    ErrorCode::CandidateMissing,
    ErrorCode::CandidateMismatch,
    ErrorCode::ExpectationMismatch,
    ErrorCode::BaselineMissing,
    ErrorCode::BaselineUnreachable,
    ErrorCode::ImageMissing,
    ErrorCode::ImagePlatformMismatch,
    ErrorCode::TestsDigestMismatch,
    ErrorCode::PathUnresolved,
];

const INTERNAL_CODES: &[ErrorCode] = &[
    ErrorCode::RecordLockConflict,
    ErrorCode::Internal,
    ErrorCode::CommitUnconfirmed,
];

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
    RunConfigParse,
    RunConfigSchema,
    ModelUnavailable,
    ModelAuth,
    ModelQuota,
    ModelRateLimited,
    ModelResponse,
    ToolEnvironment,
    CommitUnconfirmed,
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
    pub const ALL: [ErrorCode; 48] = [
        ErrorCode::RunConfigParse,
        ErrorCode::RunConfigSchema,
        ErrorCode::ModelUnavailable,
        ErrorCode::ModelAuth,
        ErrorCode::ModelQuota,
        ErrorCode::ModelRateLimited,
        ErrorCode::ModelResponse,
        ErrorCode::ToolEnvironment,
        ErrorCode::CommitUnconfirmed,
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
        match self {
            ErrorCode::RunConfigParse => "run-config-parse",
            ErrorCode::RunConfigSchema => "run-config-schema",
            ErrorCode::ModelUnavailable => "model-unavailable",
            ErrorCode::ModelAuth => "model-auth",
            ErrorCode::ModelQuota => "model-quota",
            ErrorCode::ModelRateLimited => "model-rate-limited",
            ErrorCode::ModelResponse => "model-response",
            ErrorCode::ToolEnvironment => "tool-environment",
            ErrorCode::CommitUnconfirmed => "commit-unconfirmed",
            ErrorCode::TaskParse => "task-parse",
            ErrorCode::TaskSchema => "task-schema",
            ErrorCode::TaskUnreadable => "task-unreadable",
            ErrorCode::BaselineMissing => "baseline-missing",
            ErrorCode::BaselineUnreachable => "baseline-unreachable",
            ErrorCode::ImageMissing => "image-missing",
            ErrorCode::ImagePlatformMismatch => "image-platform-mismatch",
            ErrorCode::TestsDigestMismatch => "tests-digest-mismatch",
            ErrorCode::MaterialsMissing => "materials-missing",
            ErrorCode::AnchorInvalid => "anchor-invalid",
            ErrorCode::PathNotAllowed => "path-not-allowed",
            ErrorCode::PatchApplyFailed => "patch-apply-failed",
            ErrorCode::DockerUnavailable => "docker-unavailable",
            ErrorCode::ImageUnavailable => "image-unavailable",
            ErrorCode::ContainerStartFailed => "container-start-failed",
            ErrorCode::ReadinessTimeout => "readiness-timeout",
            ErrorCode::MaterialsNotReadonly => "materials-not-readonly",
            ErrorCode::MaterialsCopyFailed => "materials-copy-failed",
            ErrorCode::BaselineCheckoutMismatch => "baseline-checkout-mismatch",
            ErrorCode::Timeout => "timeout",
            ErrorCode::MissingCheck => "missing-check",
            ErrorCode::DuplicateCheck => "duplicate-check",
            ErrorCode::UnknownCheck => "unknown-check",
            ErrorCode::CheckOrderMismatch => "check-order-mismatch",
            ErrorCode::MalformedResult => "malformed-result",
            ErrorCode::ResultReadTimeout => "result-read-timeout",
            ErrorCode::EntrypointNonzero => "entrypoint-nonzero",
            ErrorCode::RecordUnreadable => "record-unreadable",
            ErrorCode::RecordIdMismatch => "record-id-mismatch",
            ErrorCode::TaskSourceMissing => "task-source-missing",
            ErrorCode::SnapshotMissing => "snapshot-missing",
            ErrorCode::SnapshotDigestMismatch => "snapshot-digest-mismatch",
            ErrorCode::SnapshotMismatch => "snapshot-mismatch",
            ErrorCode::CandidateMissing => "candidate-missing",
            ErrorCode::CandidateMismatch => "candidate-mismatch",
            ErrorCode::ExpectationMismatch => "expectation-mismatch",
            ErrorCode::PathUnresolved => "path-unresolved",
            ErrorCode::RecordLockConflict => "record-lock-conflict",
            ErrorCode::Internal => "internal",
        }
    }

    /// Parses a contract spelling, returning `None` for unknown values.
    pub fn from_slug(value: &str) -> Option<ErrorCode> {
        ErrorCode::ALL
            .into_iter()
            .find(|code| code.as_str() == value)
    }

    /// Stages that accept this code, in contract order.
    pub fn stages(self) -> &'static [Stage] {
        match self {
            ErrorCode::RunConfigParse | ErrorCode::RunConfigSchema => AGENT_INPUT_ONLY,
            ErrorCode::ModelUnavailable
            | ErrorCode::ModelAuth
            | ErrorCode::ModelQuota
            | ErrorCode::ModelRateLimited
            | ErrorCode::ModelResponse => MODEL_SERVICE_ONLY,
            ErrorCode::ToolEnvironment => TOOL_ENVIRONMENT_ONLY,
            ErrorCode::TaskParse
            | ErrorCode::TaskSchema
            | ErrorCode::TaskUnreadable
            | ErrorCode::MaterialsMissing
            | ErrorCode::AnchorInvalid => TASK_INPUT_ONLY,
            ErrorCode::BaselineMissing
            | ErrorCode::BaselineUnreachable
            | ErrorCode::ImageMissing
            | ErrorCode::TestsDigestMismatch => TASK_INPUT_AND_REGRADE,
            ErrorCode::ImagePlatformMismatch => PLATFORM_STAGES,
            ErrorCode::PathNotAllowed => PATCH_SCOPE_ONLY,
            ErrorCode::PatchApplyFailed => PATCH_APPLY_ONLY,
            ErrorCode::DockerUnavailable
            | ErrorCode::ImageUnavailable
            | ErrorCode::ContainerStartFailed
            | ErrorCode::ReadinessTimeout
            | ErrorCode::MaterialsNotReadonly
            | ErrorCode::MaterialsCopyFailed
            | ErrorCode::BaselineCheckoutMismatch => ENVIRONMENT_ONLY,
            ErrorCode::Timeout => GRADING_TIMEOUT_ONLY,
            ErrorCode::MissingCheck
            | ErrorCode::DuplicateCheck
            | ErrorCode::UnknownCheck
            | ErrorCode::CheckOrderMismatch
            | ErrorCode::MalformedResult
            | ErrorCode::ResultReadTimeout
            | ErrorCode::EntrypointNonzero => GRADING_INCOMPLETE_ONLY,
            ErrorCode::RecordUnreadable
            | ErrorCode::RecordIdMismatch
            | ErrorCode::TaskSourceMissing
            | ErrorCode::SnapshotMissing
            | ErrorCode::SnapshotDigestMismatch
            | ErrorCode::SnapshotMismatch
            | ErrorCode::CandidateMissing
            | ErrorCode::CandidateMismatch
            | ErrorCode::ExpectationMismatch
            | ErrorCode::PathUnresolved => REGRADE_INPUT_ONLY,
            ErrorCode::RecordLockConflict | ErrorCode::Internal | ErrorCode::CommitUnconfirmed => {
                INTERNAL_ONLY
            }
        }
    }
}

const AGENT_INPUT_ONLY: &[Stage] = &[Stage::AgentInput];
const MODEL_SERVICE_ONLY: &[Stage] = &[Stage::ModelService];
const TOOL_ENVIRONMENT_ONLY: &[Stage] = &[Stage::ToolEnvironment];
const TASK_INPUT_ONLY: &[Stage] = &[Stage::TaskInput];
const TASK_INPUT_AND_REGRADE: &[Stage] = &[Stage::TaskInput, Stage::RegradeInput];
const PLATFORM_STAGES: &[Stage] = &[Stage::TaskInput, Stage::Environment, Stage::RegradeInput];
const PATCH_SCOPE_ONLY: &[Stage] = &[Stage::PatchScope];
const PATCH_APPLY_ONLY: &[Stage] = &[Stage::PatchApply];
const ENVIRONMENT_ONLY: &[Stage] = &[Stage::Environment];
const GRADING_TIMEOUT_ONLY: &[Stage] = &[Stage::GradingTimeout];
const GRADING_INCOMPLETE_ONLY: &[Stage] = &[Stage::GradingIncomplete];
const REGRADE_INPUT_ONLY: &[Stage] = &[Stage::RegradeInput];
const INTERNAL_ONLY: &[Stage] = &[Stage::Internal];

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
