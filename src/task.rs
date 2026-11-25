//! Task record parsing, structural validation and path resolution.
//!
//! Field names and rules follow `specs/001-fixed-task-grading/data-model.md` §1
//! and `contracts/task-record.schema.json`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, Result, Stage, StageError};
use crate::record::TaskSource;

/// Supported `schemaVersion`.
pub const TASK_SCHEMA_VERSION: u32 = 1;

/// The only supported container platform.
pub const PLATFORM_LINUX_AMD64: &str = "linux/amd64";

/// Placeholder that must appear exactly once in `grading.entrypoint`.
pub const RESULTS_PLACEHOLDER: &str = "{results}";

/// The parsed task file (`task.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskRecord {
    pub schema_version: u32,
    pub task_id: String,
    pub task_version: String,
    pub problem_statement: String,
    pub baseline: Baseline,
    pub image: ImageSpec,
    pub grading: GradingSpec,
    pub expected_checks: Vec<ExpectedCheck>,
    pub allowed_paths: Vec<String>,
    pub timeouts: Timeouts,
    pub budgets: Budgets,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Baseline {
    pub repository: String,
    pub commit: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageSpec {
    pub reference: String,
    pub digest: String,
    pub platform: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GradingSpec {
    pub materials_dir: String,
    pub tests_digest: String,
    pub entrypoint: Vec<String>,
    pub results_path: String,
    pub workspace: String,
    pub worktree: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExpectedCheck {
    pub id: String,
    pub kind: CheckKind,
    pub description: String,
}

/// `expectedChecks[].kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckKind {
    Goal,
    Regression,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Timeouts {
    pub grading_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Budgets {
    pub agent_wall_clock_seconds: u64,
    pub max_model_requests: u64,
}

/// Task paths resolved against the directory that contains `task.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTaskPaths {
    pub task_file: PathBuf,
    pub base_dir: PathBuf,
    pub problem_statement: PathBuf,
    pub repository: PathBuf,
    pub materials_dir: PathBuf,
}

/// A task together with its absolute anchor and resolved paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedTask {
    pub task: TaskRecord,
    pub source: TaskSource,
    pub paths: ResolvedTaskPaths,
}

impl TaskRecord {
    /// Semantic validation that does not touch the filesystem.
    ///
    /// Ordered rules:
    /// - `schemaVersion == 1` and `taskVersion` matches `^\d+\.\d+\.\d+$`.
    /// - Non-empty `taskId`, `problemStatement`, `baseline.repository`,
    ///   `image.reference`, `grading.materialsDir`, and every `entrypoint` item.
    /// - `baseline.commit` matches `^[0-9a-f]{40}$`.
    /// - `image.digest` matches `^sha256:[0-9a-f]{64}$`; `image.platform` is
    ///   exactly `linux/amd64`.
    /// - `grading.testsDigest` matches the digest pattern.
    /// - `grading.entrypoint` is non-empty and contains exactly one element
    ///   equal to `{results}`.
    /// - `workspace`, `worktree`, `resultsPath` are absolute POSIX container
    ///   paths; `worktree` is below `workspace`; `resultsPath` is not below
    ///   `worktree`.
    /// - `expectedChecks` is non-empty, ids match `^[a-z0-9][a-z0-9-]*$` and
    ///   are unique, and no two entries are identical.
    /// - `allowedPaths` is non-empty; entries are relative, non-empty and free
    ///   of `..` segments.
    /// - `timeouts.gradingSeconds`, `budgets.*` are positive.
    ///
    /// Every violation is a `task-input` / `task-schema` error.
    pub fn validate_structure(&self) -> Result<()> {
        Ok(())
    }

    /// Resolves `problemStatement`, `baseline.repository` and
    /// `grading.materialsDir` against the directory containing `task_file`.
    ///
    /// Absolute values are kept as-is. The returned `task_file` and `base_dir`
    /// are always absolute.
    pub fn resolve_paths(&self, _task_file: &Path) -> Result<ResolvedTaskPaths> {
        Err(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            "task path resolution is not implemented",
        ))
    }

    /// Builds the record anchor: absolute `file`, absolute `baseDir` and the
    /// `sha256:` digest of the task file bytes.
    pub fn task_source(&self, _task_file: &Path) -> Result<TaskSource> {
        Err(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            "task source anchoring is not implemented",
        ))
    }

    /// Filesystem checks: the materials directory exists and
    /// `grading.testsDigest` matches [`crate::digest::materials_digest`].
    ///
    /// Missing directory → `task-input` / `materials-missing`; digest
    /// mismatch → `task-input` / `tests-digest-mismatch`.
    pub fn verify_files(&self, _task_file: &Path) -> Result<ResolvedTaskPaths> {
        Err(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            "materials verification is not implemented",
        ))
    }
}

/// Parses task bytes.
///
/// JSON syntax errors map to `task-input` / `task-parse`; shape errors
/// (missing/unknown fields, wrong types) map to `task-input` / `task-schema`.
pub fn parse_task(_bytes: &[u8]) -> Result<TaskRecord> {
    Err(StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "task parsing is not implemented",
    ))
}

/// Reads, parses, structurally validates and anchors `task_file`.
///
/// Unreadable files map to `task-input` / `task-unreadable`.
pub fn load_task(_task_file: &Path) -> Result<LoadedTask> {
    Err(StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "task loading is not implemented",
    ))
}
