//! Container runner abstraction, deadline budgets and Docker CLI helpers.
//!
//! Contract points pinned here:
//! - `docker run` uses `--pull=never --platform linux/amd64`.
//! - Readiness is probed as the grading user (`65534:65534`) with
//!   `test -f <workspace>/.ready && test -w <workspace>`.
//! - `/grading` must reject writes from the grading user.
//! - Start, readiness, materials copy, permission probe, result read and
//!   cleanup have the deadlines returned by [`timeout_for`] (10/10/30/10/10/10
//!   seconds); the grading command uses the task/CLI timeout.

use std::path::Path;
use std::time::Duration;

use crate::error::{ErrorCode, Result, Stage, StageError};
use crate::record::{Cleanup, GradeRecord};

/// The only supported image platform.
pub const PLATFORM_LINUX_AMD64: &str = "linux/amd64";

/// Container path holding the read-only grading materials.
pub const GRADING_ROOT: &str = "/grading";

/// User the graded code runs as (nobody:nogroup).
pub const RUNTIME_USER: &str = "65534:65534";

/// File created by the container entrypoint once `/workspace` is usable.
pub const READY_FILE: &str = ".ready";

/// Start deadline.
pub const START_TIMEOUT: Duration = Duration::from_secs(10);
/// Readiness probe deadline.
pub const READINESS_TIMEOUT: Duration = Duration::from_secs(10);
/// Materials/input copy deadline.
pub const COPY_TIMEOUT: Duration = Duration::from_secs(30);
/// Materials write-rejection probe deadline.
pub const PERMISSION_TIMEOUT: Duration = Duration::from_secs(10);
/// Result file read deadline.
pub const RESULT_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Container removal deadline.
pub const CLEANUP_TIMEOUT: Duration = Duration::from_secs(10);

/// Phases with a fixed deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimeoutPhase {
    Start,
    Readiness,
    Copy,
    Permission,
    Grading,
    ResultRead,
    Cleanup,
}

/// Fixed deadline for `phase`.
///
/// `TimeoutPhase::Grading` has no fixed deadline; use [`grading_timeout`].
pub fn timeout_for(_phase: TimeoutPhase) -> Duration {
    Duration::ZERO
}

/// Grading deadline: `override_seconds` wins when present, otherwise
/// `task_seconds`.
pub fn grading_timeout(_task_seconds: u64, _override_seconds: Option<u64>) -> Duration {
    Duration::ZERO
}

/// How a single container command failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandFailure {
    /// The command exceeded its deadline and was terminated.
    TimedOut,
    /// The command ran and exited unsuccessfully.
    Failed { status: Option<i32>, stderr: String },
    /// The command could not be started at all.
    Missing(String),
}

/// Result of `docker image inspect`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageInspect {
    pub id: String,
    pub repo_digests: Vec<String>,
    pub platform: String,
}

impl ImageInspect {
    /// Digest from the first repo digest (`rust@sha256:…` → `sha256:…`).
    pub fn digest(&self) -> Option<String> {
        None
    }

    /// `environment` / `image-platform-mismatch` when the platform is not
    /// `linux/amd64`.
    pub fn verify_platform(&self) -> Result<()> {
        Ok(())
    }
}

/// Parses `docker image inspect --format '{{.Id}} {{json .RepoDigests}} {{.Os}}/{{.Architecture}}'`.
///
/// Example: `sha256:867f… ["rust@sha256:867f…"] linux/amd64`.
/// Unparseable output → `environment` / `image-unavailable`.
pub fn parse_image_inspect(_output: &str) -> Result<ImageInspect> {
    Err(StageError::new(
        Stage::Environment,
        ErrorCode::ImageUnavailable,
        "image inspect parsing is not implemented",
    ))
}

/// Maps a failed/missing `docker image inspect` to `environment` / `image-unavailable`.
pub fn inspect_error(_failure: CommandFailure) -> StageError {
    StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "image inspect error mapping is not implemented",
    )
}

/// `docker run` failure or timeout → `environment` / `container-start-failed`.
pub fn start_error(_failure: CommandFailure) -> StageError {
    StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "start error mapping is not implemented",
    )
}

/// Readiness probe failure or timeout → `environment` / `readiness-timeout`.
pub fn readiness_error(_failure: CommandFailure) -> StageError {
    StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "readiness error mapping is not implemented",
    )
}

/// Input/materials copy failure or timeout → `environment` / `materials-copy-failed`.
pub fn copy_error(_failure: CommandFailure) -> StageError {
    StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "copy error mapping is not implemented",
    )
}

/// Permission probe failure or timeout → `environment` / `materials-not-readonly`.
pub fn permission_error(_failure: CommandFailure) -> StageError {
    StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "permission error mapping is not implemented",
    )
}

/// Result file read failure or timeout → `grading-incomplete` / `result-read-timeout`.
pub fn result_read_error(_failure: CommandFailure) -> StageError {
    StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "result read error mapping is not implemented",
    )
}

/// Container creation request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerSpec {
    pub image: String,
    pub platform: String,
}

impl ContainerSpec {
    pub fn new(image: impl Into<String>) -> Self {
        Self {
            image: image.into(),
            platform: PLATFORM_LINUX_AMD64.to_string(),
        }
    }
}

/// Opaque container identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerId(pub String);

/// What the readiness probe observed inside the container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeReport {
    /// `<workspace>/.ready` exists.
    pub ready_file: bool,
    /// `<workspace>` accepts writes from the grading user.
    pub writable: bool,
}

impl ProbeReport {
    /// Ready only when both facts hold.
    pub fn ready(&self) -> bool {
        self.ready_file && self.writable
    }
}

/// Captured process output inside the container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutput {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Container operations used by the grading orchestrator.
///
/// [`FakeRunner`] implements this deterministically for tests; the Docker CLI
/// implementation is added in T014.
pub trait ContainerRunner {
    fn inspect_image(&self, reference: &str) -> std::result::Result<ImageInspect, CommandFailure>;

    fn start(&self, spec: &ContainerSpec) -> std::result::Result<ContainerId, CommandFailure>;

    /// Probes `<workspace>/.ready` and workspace writability as [`RUNTIME_USER`].
    fn probe_workspace(
        &self,
        container: &ContainerId,
    ) -> std::result::Result<ProbeReport, CommandFailure>;

    /// Attempts a write inside [`GRADING_ROOT`] as [`RUNTIME_USER`].
    ///
    /// `Ok(true)` means the write was rejected (materials are read-only).
    fn materials_write_denied(
        &self,
        container: &ContainerId,
    ) -> std::result::Result<bool, CommandFailure>;

    fn copy_in(
        &self,
        container: &ContainerId,
        host: &Path,
        dest: &str,
    ) -> std::result::Result<(), CommandFailure>;

    fn exec(
        &self,
        container: &ContainerId,
        command: &[String],
    ) -> std::result::Result<ExecOutput, CommandFailure>;

    fn read_file(
        &self,
        container: &ContainerId,
        path: &str,
    ) -> std::result::Result<Vec<u8>, CommandFailure>;

    fn remove(&self, container: &ContainerId) -> std::result::Result<(), CommandFailure>;
}

/// Polls [`ContainerRunner::probe_workspace`] until the container is ready or
/// `deadline` elapses.
///
/// Probe failure/timeout → `readiness_error`; deadline without a ready report
/// → `environment` / `readiness-timeout`.
pub fn wait_ready(
    _runner: &dyn ContainerRunner,
    _container: &ContainerId,
    _deadline: Duration,
) -> Result<ProbeReport> {
    Err(StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "readiness polling is not implemented",
    ))
}

/// Verifies [`GRADING_ROOT`] rejects writes from the grading user.
///
/// A successful write → `environment` / `materials-not-readonly`;
/// probe failure/timeout → `permission_error`.
pub fn verify_materials_readonly(
    _runner: &dyn ContainerRunner,
    _container: &ContainerId,
) -> Result<()> {
    Ok(())
}

/// Builds the `docker run` argument vector.
///
/// Must begin with `run`, include `--pull=never`, include `--platform` followed
/// by `linux/amd64`, and end with the image reference.
pub fn run_args(_spec: &ContainerSpec) -> Vec<String> {
    Vec::new()
}

/// Deterministic test double: failures are selected up front instead of
/// depending on a real Docker engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeRunner {
    pub image: Option<ImageInspect>,
    pub ready_file: bool,
    pub workspace_writable: bool,
    /// When `true`, writing into [`GRADING_ROOT`] succeeds (a contract breach).
    pub materials_writable: bool,
    pub failure: Option<FakeFailure>,
}

/// Scripted failure point for [`FakeRunner`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FakeFailure {
    Start,
    Readiness,
    Permission,
    Copy,
    ResultRead,
    Cleanup,
}

impl FakeRunner {
    /// Ready container with read-only materials and a known image.
    pub fn ready() -> Self {
        Self {
            image: Some(default_image()),
            ready_file: true,
            workspace_writable: true,
            materials_writable: false,
            failure: None,
        }
    }

    /// `.ready` never appears.
    pub fn not_ready() -> Self {
        Self {
            ready_file: false,
            ..Self::ready()
        }
    }

    /// `.ready` exists but the workspace rejects writes.
    pub fn not_writable() -> Self {
        Self {
            workspace_writable: false,
            ..Self::ready()
        }
    }

    /// Materials accept writes (the read-only guarantee is broken).
    pub fn materials_writable() -> Self {
        Self {
            materials_writable: true,
            ..Self::ready()
        }
    }

    /// Fails or times out at `failure`.
    pub fn failing(failure: FakeFailure) -> Self {
        Self {
            failure: Some(failure),
            ..Self::ready()
        }
    }

    pub fn with_image(mut self, image: ImageInspect) -> Self {
        self.image = Some(image);
        self
    }
}

impl Default for FakeRunner {
    fn default() -> Self {
        Self::ready()
    }
}

fn default_image() -> ImageInspect {
    ImageInspect {
        id: format!("sha256:{}", "8".repeat(64)),
        repo_digests: vec![format!("rust@sha256:{}", "9".repeat(64))],
        platform: PLATFORM_LINUX_AMD64.to_string(),
    }
}

impl ContainerRunner for FakeRunner {
    fn inspect_image(&self, _reference: &str) -> std::result::Result<ImageInspect, CommandFailure> {
        self.image.clone().ok_or_else(|| CommandFailure::Failed {
            status: Some(1),
            stderr: "no such image".to_string(),
        })
    }

    fn start(&self, _spec: &ContainerSpec) -> std::result::Result<ContainerId, CommandFailure> {
        match self.failure {
            Some(FakeFailure::Start) => Err(CommandFailure::TimedOut),
            _ => Ok(ContainerId("fake-container".to_string())),
        }
    }

    fn probe_workspace(
        &self,
        _container: &ContainerId,
    ) -> std::result::Result<ProbeReport, CommandFailure> {
        match self.failure {
            Some(FakeFailure::Readiness) => Err(CommandFailure::TimedOut),
            _ => Ok(ProbeReport {
                ready_file: self.ready_file,
                writable: self.workspace_writable,
            }),
        }
    }

    fn materials_write_denied(
        &self,
        _container: &ContainerId,
    ) -> std::result::Result<bool, CommandFailure> {
        match self.failure {
            Some(FakeFailure::Permission) => Err(CommandFailure::TimedOut),
            _ => Ok(!self.materials_writable),
        }
    }

    fn copy_in(
        &self,
        _container: &ContainerId,
        _host: &Path,
        _dest: &str,
    ) -> std::result::Result<(), CommandFailure> {
        match self.failure {
            Some(FakeFailure::Copy) => Err(CommandFailure::TimedOut),
            _ => Ok(()),
        }
    }

    fn exec(
        &self,
        _container: &ContainerId,
        _command: &[String],
    ) -> std::result::Result<ExecOutput, CommandFailure> {
        Ok(ExecOutput {
            status: 0,
            stdout: String::new(),
            stderr: String::new(),
        })
    }

    fn read_file(
        &self,
        _container: &ContainerId,
        _path: &str,
    ) -> std::result::Result<Vec<u8>, CommandFailure> {
        match self.failure {
            Some(FakeFailure::ResultRead) => Err(CommandFailure::TimedOut),
            _ => Ok(Vec::new()),
        }
    }

    fn remove(&self, _container: &ContainerId) -> std::result::Result<(), CommandFailure> {
        match self.failure {
            Some(FakeFailure::Cleanup) => Err(CommandFailure::Failed {
                status: Some(1),
                stderr: "remove failed".to_string(),
            }),
            _ => Ok(()),
        }
    }
}

/// Cleanup facts for one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupResult {
    pub attempted: bool,
    pub container_removed: Option<bool>,
    pub message: Option<String>,
}

impl CleanupResult {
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

    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            attempted: true,
            container_removed: Some(false),
            message: Some(message.into()),
        }
    }

    /// Maps the `docker rm -f` outcome:
    /// - `Ok(())` → attempted and removed,
    /// - `Err(failure)` → attempted, not removed, message describing the failure.
    pub fn from_remove(_result: std::result::Result<(), CommandFailure>) -> Self {
        Self::not_attempted()
    }

    pub fn to_record(&self) -> Cleanup {
        Cleanup {
            attempted: self.attempted,
            container_removed: self.container_removed,
            message: self.message.clone(),
        }
    }
}

/// Applies cleanup facts to `record`:
/// - sets `cleanup`,
/// - appends a warning when cleanup was attempted but the container was not
///   removed,
/// - never changes `outcome`, `stage`, `error` or `checks`.
pub fn apply_cleanup(_record: &mut GradeRecord, _result: &CleanupResult) {}
