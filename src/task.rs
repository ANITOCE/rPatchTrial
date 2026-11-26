//! Task record parsing, structural validation and path resolution.
//!
//! Field names and rules follow `specs/001-fixed-task-grading/data-model.md` §1
//! and `contracts/task-record.schema.json`.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::digest;
use crate::error::{ErrorCode, Result, Stage, StageError};
use crate::gitrepo;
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
///
/// `raw_bytes` are the exact bytes that were parsed and digested; grading
/// writes the task snapshot from them instead of re-reading the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedTask {
    pub task: TaskRecord,
    pub source: TaskSource,
    pub paths: ResolvedTaskPaths,
    pub raw_bytes: Vec<u8>,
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
        if self.schema_version != TASK_SCHEMA_VERSION {
            return Err(schema_error(format!(
                "schemaVersion must be {TASK_SCHEMA_VERSION}, found {}",
                self.schema_version
            )));
        }
        if !is_semver(&self.task_version) {
            return Err(schema_error(format!(
                "taskVersion {:?} is not MAJOR.MINOR.PATCH",
                self.task_version
            )));
        }
        for (name, value) in [
            ("taskId", &self.task_id),
            ("problemStatement", &self.problem_statement),
            ("baseline.repository", &self.baseline.repository),
            ("image.reference", &self.image.reference),
            ("grading.materialsDir", &self.grading.materials_dir),
        ] {
            if value.is_empty() {
                return Err(schema_error(format!("{name} must not be empty")));
            }
        }
        if !is_lower_hex(&self.baseline.commit, 40) {
            return Err(schema_error(
                "baseline.commit must be 40 lowercase hex characters",
            ));
        }
        if !digest::is_digest(&self.image.digest) {
            return Err(schema_error("image.digest must be a sha256 digest"));
        }
        if self.image.platform != PLATFORM_LINUX_AMD64 {
            return Err(schema_error(format!(
                "image.platform must be {PLATFORM_LINUX_AMD64}"
            )));
        }
        if !digest::is_digest(&self.grading.tests_digest) {
            return Err(schema_error("grading.testsDigest must be a sha256 digest"));
        }
        self.validate_entrypoint()?;
        self.validate_container_paths()?;
        self.validate_expected_checks()?;
        self.validate_allowed_paths()?;
        if self.timeouts.grading_seconds == 0 {
            return Err(schema_error("timeouts.gradingSeconds must be positive"));
        }
        if self.budgets.agent_wall_clock_seconds == 0 {
            return Err(schema_error(
                "budgets.agentWallClockSeconds must be positive",
            ));
        }
        if self.budgets.max_model_requests == 0 {
            return Err(schema_error("budgets.maxModelRequests must be positive"));
        }
        Ok(())
    }

    fn validate_entrypoint(&self) -> Result<()> {
        if self.grading.entrypoint.is_empty() {
            return Err(schema_error("grading.entrypoint must not be empty"));
        }
        if self.grading.entrypoint.iter().any(String::is_empty) {
            return Err(schema_error("grading.entrypoint items must not be empty"));
        }
        let placeholders = self
            .grading
            .entrypoint
            .iter()
            .filter(|item| item.as_str() == RESULTS_PLACEHOLDER)
            .count();
        if placeholders != 1 {
            return Err(schema_error(format!(
                "grading.entrypoint must contain exactly one {RESULTS_PLACEHOLDER} item"
            )));
        }
        if self.grading.entrypoint[0] == RESULTS_PLACEHOLDER {
            return Err(schema_error(
                "grading.entrypoint must start with an executable",
            ));
        }
        Ok(())
    }

    fn validate_container_paths(&self) -> Result<()> {
        for (name, value) in [
            ("grading.workspace", &self.grading.workspace),
            ("grading.worktree", &self.grading.worktree),
            ("grading.resultsPath", &self.grading.results_path),
        ] {
            if !is_posix_absolute(value) {
                return Err(schema_error(format!(
                    "{name} must be an absolute POSIX container path"
                )));
            }
        }
        if !is_below(&self.grading.worktree, &self.grading.workspace) {
            return Err(schema_error(
                "grading.worktree must be below grading.workspace",
            ));
        }
        if is_below_or_equal(&self.grading.results_path, &self.grading.worktree) {
            return Err(schema_error(
                "grading.resultsPath must be outside grading.worktree",
            ));
        }
        if is_below_or_equal(&self.grading.materials_dir, &self.grading.worktree) {
            return Err(schema_error(
                "grading.materialsDir must be outside grading.worktree",
            ));
        }
        Ok(())
    }

    fn validate_expected_checks(&self) -> Result<()> {
        if self.expected_checks.is_empty() {
            return Err(schema_error("expectedChecks must not be empty"));
        }
        for (index, check) in self.expected_checks.iter().enumerate() {
            if !is_check_id(&check.id) {
                return Err(schema_error(format!(
                    "expectedChecks[{index}].id {:?} is not a valid check id",
                    check.id
                )));
            }
            if check.description.is_empty() {
                return Err(schema_error(format!(
                    "expectedChecks[{index}].description must not be empty"
                )));
            }
            if self.expected_checks[..index]
                .iter()
                .any(|earlier| earlier == check)
            {
                return Err(schema_error(format!(
                    "expectedChecks[{index}] duplicates an earlier entry"
                )));
            }
            if self.expected_checks[..index]
                .iter()
                .any(|earlier| earlier.id == check.id)
            {
                return Err(schema_error(format!(
                    "expectedChecks[{index}].id {:?} is not unique",
                    check.id
                )));
            }
        }
        Ok(())
    }

    fn validate_allowed_paths(&self) -> Result<()> {
        if self.allowed_paths.is_empty() {
            return Err(schema_error("allowedPaths must not be empty"));
        }
        for path in &self.allowed_paths {
            if path.is_empty() {
                return Err(schema_error("allowedPaths entries must not be empty"));
            }
            if path.starts_with('/') || path.starts_with('\\') || Path::new(path).is_absolute() {
                return Err(schema_error(format!(
                    "allowedPaths entry {path:?} must be relative"
                )));
            }
            if path.split(['/', '\\']).any(|segment| segment == "..") {
                return Err(schema_error(format!(
                    "allowedPaths entry {path:?} must not contain .. segments"
                )));
            }
        }
        Ok(())
    }

    /// Resolves `problemStatement`, `baseline.repository` and
    /// `grading.materialsDir` against the directory containing `task_file`.
    ///
    /// Absolute values are kept as-is. The returned `task_file` and `base_dir`
    /// are always absolute.
    pub fn resolve_paths(&self, task_file: &Path) -> Result<ResolvedTaskPaths> {
        let task_file = absolute_path(task_file)?;
        let base_dir = task_file
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| task_file.clone());
        Ok(ResolvedTaskPaths {
            task_file,
            base_dir: base_dir.clone(),
            problem_statement: resolve_against(&base_dir, &self.problem_statement),
            repository: resolve_against(&base_dir, &self.baseline.repository),
            materials_dir: resolve_against(&base_dir, &self.grading.materials_dir),
        })
    }

    /// Builds the record anchor: absolute `file`, absolute `baseDir` and the
    /// `sha256:` digest of the task file bytes.
    pub fn task_source(&self, task_file: &Path) -> Result<TaskSource> {
        let bytes = read_task_file(task_file)?;
        self.task_source_from_bytes(task_file, &bytes)
    }

    /// Builds the record anchor for bytes that were already read.
    ///
    /// Grading digests the bytes it parsed so a concurrent rewrite cannot make
    /// `taskSource.digest` describe different content.
    pub fn task_source_from_bytes(&self, task_file: &Path, bytes: &[u8]) -> Result<TaskSource> {
        task_source_from_bytes(task_file, bytes)
    }

    /// Filesystem anchors: `problemStatement` is an existing regular file and
    /// `baseline.repository` is the root of an existing Git work tree.
    ///
    /// Both violations are `task-input` / `anchor-invalid`; commit resolution
    /// and reachability stay with [`crate::gitrepo::verify_baseline`] and keep
    /// `baseline-missing` / `baseline-unreachable`.
    pub fn verify_anchors(&self, task_file: &Path) -> Result<ResolvedTaskPaths> {
        let paths = self.resolve_paths(task_file)?;
        if !paths.problem_statement.is_file() {
            return Err(anchor_error(format!(
                "problem statement {} is not an existing file",
                paths.problem_statement.display()
            )));
        }
        gitrepo::verify_repository(&paths.repository)?;
        Ok(paths)
    }

    /// Filesystem checks: the materials directory exists and
    /// `grading.testsDigest` matches [`crate::digest::materials_digest`].
    ///
    /// Missing directory → `task-input` / `materials-missing`; digest
    /// mismatch → `task-input` / `tests-digest-mismatch`.
    pub fn verify_files(&self, task_file: &Path) -> Result<ResolvedTaskPaths> {
        let paths = self.resolve_paths(task_file)?;
        if !paths.materials_dir.is_dir() {
            return Err(StageError::new(
                Stage::TaskInput,
                ErrorCode::MaterialsMissing,
                format!(
                    "materials directory {} is missing",
                    paths.materials_dir.display()
                ),
            ));
        }
        let actual = digest::materials_digest(&paths.materials_dir)?;
        if actual != self.grading.tests_digest {
            return Err(StageError::new(
                Stage::TaskInput,
                ErrorCode::TestsDigestMismatch,
                format!(
                    "grading materials digest {actual} does not match {}",
                    self.grading.tests_digest
                ),
            ));
        }
        Ok(paths)
    }
}

/// Builds a record anchor from `task_file` and bytes that were already read.
///
/// The digest always covers `bytes`, never a second read of the file.
pub fn task_source_from_bytes(task_file: &Path, bytes: &[u8]) -> Result<TaskSource> {
    let task_file = absolute_path(task_file)?;
    let base_dir = task_file
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| task_file.clone());
    Ok(TaskSource {
        file: task_file.to_string_lossy().into_owned(),
        base_dir: base_dir.to_string_lossy().into_owned(),
        digest: Some(digest::sha256_digest(bytes)),
    })
}

fn schema_error(message: impl Into<String>) -> StageError {
    StageError::new(Stage::TaskInput, ErrorCode::TaskSchema, message)
}

fn anchor_error(message: impl Into<String>) -> StageError {
    StageError::new(Stage::TaskInput, ErrorCode::AnchorInvalid, message)
}

fn is_lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_semver(value: &str) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn is_check_id(value: &str) -> bool {
    let mut bytes = value.bytes();
    match bytes.next() {
        Some(first) if first.is_ascii_lowercase() || first.is_ascii_digit() => {}
        _ => return false,
    }
    bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn is_posix_absolute(value: &str) -> bool {
    value.starts_with('/') && !value.contains('\\')
}

fn normalized_container_path(value: &str) -> &str {
    if value.len() > 1 {
        value.trim_end_matches('/')
    } else {
        value
    }
}

fn is_below(path: &str, parent: &str) -> bool {
    let path = normalized_container_path(path);
    let parent = normalized_container_path(parent);
    path.len() > parent.len() && path.starts_with(parent) && path[parent.len()..].starts_with('/')
}

fn is_below_or_equal(path: &str, parent: &str) -> bool {
    normalized_container_path(path) == normalized_container_path(parent) || is_below(path, parent)
}

fn absolute_path(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    std::env::current_dir()
        .map(|current| current.join(path))
        .map_err(|error| {
            StageError::new(
                Stage::Internal,
                ErrorCode::Internal,
                format!("cannot resolve the current directory: {error}"),
            )
        })
}

/// Resolves a task-relative path against an explicit base directory.
///
/// `grade` anchors on the parsing task file, `regrade` on the recorded
/// `taskSource.baseDir`; both must use the same resolution.
pub fn resolve_against(base_dir: &Path, value: &str) -> PathBuf {
    let path = Path::new(value);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base_dir.join(path)
    }
}

/// Parses task bytes.
///
/// JSON syntax errors map to `task-input` / `task-parse`; shape errors
/// (missing/unknown fields, wrong types) map to `task-input` / `task-schema`.
pub fn parse_task(bytes: &[u8]) -> Result<TaskRecord> {
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|error| {
        StageError::new(
            Stage::TaskInput,
            ErrorCode::TaskParse,
            format!("task file is not valid JSON: {error}"),
        )
    })?;
    serde_json::from_value(value).map_err(|error| {
        StageError::new(
            Stage::TaskInput,
            ErrorCode::TaskSchema,
            format!("task file does not match the schema: {error}"),
        )
    })
}

/// Reads, parses, structurally validates and anchors `task_file`.
///
/// Unreadable files map to `task-input` / `task-unreadable`.
pub fn load_task(task_file: &Path) -> Result<LoadedTask> {
    let bytes = read_task_file(task_file)?;
    load_task_bytes(task_file, &bytes)
}

/// Reads the task file exactly once.
///
/// Unreadable files map to `task-input` / `task-unreadable`.
pub fn read_task_file(task_file: &Path) -> Result<Vec<u8>> {
    fs::read(task_file).map_err(|error| {
        StageError::new(
            Stage::TaskInput,
            ErrorCode::TaskUnreadable,
            format!("cannot read {}: {error}", task_file.display()),
        )
    })
}

/// Parses, validates and anchors bytes that were read from `task_file`.
///
/// The parsed structure, `taskSource.digest` and the returned `raw_bytes` all
/// come from the same slice.
pub fn load_task_bytes(task_file: &Path, bytes: &[u8]) -> Result<LoadedTask> {
    let task = parse_task(bytes)?;
    task.validate_structure()?;
    let source = task.task_source_from_bytes(task_file, bytes)?;
    let paths = task.resolve_paths(task_file)?;
    Ok(LoadedTask {
        task,
        source,
        paths,
        raw_bytes: bytes.to_vec(),
    })
}
