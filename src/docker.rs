//! Container runner abstraction, deadline budgets and Docker CLI helpers.
//!
//! Contract points pinned here:
//! - `docker run` uses `--pull=never --platform linux/amd64`.
//! - Readiness is probed as the grading user (`65534:65534`) with
//!   `test -f <workspace>/.ready && test -w <workspace>`.
//! - `/grading` is sealed read-only as root (`chmod -R a-w`) after the copy
//!   and must then reject writes from the grading user for every entry. A
//!   probe whose own tools fail reports that instead of a rejected write.
//! - Start, readiness, materials copy, permission probe, result read and
//!   cleanup have the deadlines returned by [`timeout_for`] (10/10/30/10/10/10
//!   seconds); the grading command uses the task/CLI timeout.

use std::cell::RefCell;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use crate::error::{ErrorCode, Result, Stage, StageError};
use crate::record::{Cleanup, GradeRecord};

/// The only supported image platform.
pub const PLATFORM_LINUX_AMD64: &str = "linux/amd64";

/// Container path holding the read-only grading materials.
pub const GRADING_ROOT: &str = "/grading";

/// Container path holding the transport inputs (baseline bundle and candidate
/// patch).
///
/// Kept outside [`GRADING_ROOT`] so a materials entry cannot share a path with
/// the bundle or the patch and overwrite bytes whose digest was already
/// verified.
pub const INPUTS_ROOT: &str = "/inputs";

/// Materials probe status: the write succeeded, i.e. the materials are writable.
pub const MATERIALS_PROBE_WRITABLE: i32 = 0;
/// Materials probe status: every write was rejected.
pub const MATERIALS_PROBE_WRITE_DENIED: i32 = 1;
/// Materials probe status: the materials root does not exist.
pub const MATERIALS_PROBE_ROOT_MISSING: i32 = 2;
/// Materials probe status: `find` or `touch` could not complete the probe.
pub const MATERIALS_PROBE_TOOL_ERROR: i32 = 3;

/// Default container workspace root.
pub const WORKSPACE_ROOT: &str = "/workspace";

/// User the graded code runs as (nobody:nogroup).
pub const RUNTIME_USER: &str = "65534:65534";

/// File created by the container entrypoint once `/workspace` is usable.
pub const READY_FILE: &str = ".ready";

/// Poll interval for readiness probes and child-process deadlines.
const POLL_INTERVAL: Duration = Duration::from_millis(100);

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
pub fn timeout_for(phase: TimeoutPhase) -> Duration {
    match phase {
        TimeoutPhase::Start => START_TIMEOUT,
        TimeoutPhase::Readiness => READINESS_TIMEOUT,
        TimeoutPhase::Copy => COPY_TIMEOUT,
        TimeoutPhase::Permission => PERMISSION_TIMEOUT,
        TimeoutPhase::Grading => Duration::ZERO,
        TimeoutPhase::ResultRead => RESULT_READ_TIMEOUT,
        TimeoutPhase::Cleanup => CLEANUP_TIMEOUT,
    }
}

/// Grading deadline: `override_seconds` wins when present, otherwise
/// `task_seconds`.
pub fn grading_timeout(task_seconds: u64, override_seconds: Option<u64>) -> Duration {
    Duration::from_secs(override_seconds.unwrap_or(task_seconds))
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
        self.repo_digests.iter().find_map(|entry| {
            entry
                .find("sha256:")
                .map(|index| entry[index..].to_string())
        })
    }

    /// `environment` / `image-platform-mismatch` when the platform is not
    /// `linux/amd64`.
    pub fn verify_platform(&self) -> Result<()> {
        if self.platform == PLATFORM_LINUX_AMD64 {
            Ok(())
        } else {
            Err(StageError::new(
                Stage::Environment,
                ErrorCode::ImagePlatformMismatch,
                format!(
                    "image platform {} does not match {PLATFORM_LINUX_AMD64}",
                    self.platform
                ),
            ))
        }
    }
}

/// Parses `docker image inspect --format '{{.Id}} {{json .RepoDigests}} {{.Os}}/{{.Architecture}}'`.
///
/// Example: `sha256:867f… ["rust@sha256:867f…"] linux/amd64`.
/// Unparseable output → `environment` / `image-unavailable`.
pub fn parse_image_inspect(output: &str) -> Result<ImageInspect> {
    let invalid = || {
        StageError::new(
            Stage::Environment,
            ErrorCode::ImageUnavailable,
            format!("unparseable docker image inspect output: {output:?}"),
        )
    };
    let start = output.find('[').ok_or_else(invalid)?;
    let end = output.rfind(']').ok_or_else(invalid)?;
    if end < start {
        return Err(invalid());
    }
    let id = output[..start].trim();
    let platform = output[end + 1..].trim();
    if id.is_empty() || platform.is_empty() {
        return Err(invalid());
    }
    let repo_digests: Vec<String> =
        serde_json::from_str(&output[start..=end]).map_err(|_| invalid())?;
    Ok(ImageInspect {
        id: id.to_string(),
        repo_digests,
        platform: platform.to_string(),
    })
}

fn describe_failure(failure: &CommandFailure) -> String {
    match failure {
        CommandFailure::TimedOut => "command exceeded its deadline".to_string(),
        CommandFailure::Failed { status, stderr } => match status {
            Some(status) => format!("command exited {status}: {}", stderr.trim()),
            None => format!("command failed: {}", stderr.trim()),
        },
        CommandFailure::Missing(detail) => format!("command could not be started: {detail}"),
    }
}

/// Maps a failed/missing `docker image inspect` to `environment` / `image-unavailable`.
pub fn inspect_error(failure: CommandFailure) -> StageError {
    StageError::new(
        Stage::Environment,
        ErrorCode::ImageUnavailable,
        format!(
            "docker image inspect failed: {}",
            describe_failure(&failure)
        ),
    )
}

/// `docker run` failure or timeout → `environment` / `container-start-failed`.
pub fn start_error(failure: CommandFailure) -> StageError {
    StageError::new(
        Stage::Environment,
        ErrorCode::ContainerStartFailed,
        format!("container start failed: {}", describe_failure(&failure)),
    )
}

/// Readiness probe failure or timeout → `environment` / `readiness-timeout`.
pub fn readiness_error(failure: CommandFailure) -> StageError {
    StageError::new(
        Stage::Environment,
        ErrorCode::ReadinessTimeout,
        format!("workspace readiness failed: {}", describe_failure(&failure)),
    )
}

/// Input/materials copy failure or timeout → `environment` / `materials-copy-failed`.
pub fn copy_error(failure: CommandFailure) -> StageError {
    StageError::new(
        Stage::Environment,
        ErrorCode::MaterialsCopyFailed,
        format!("materials copy failed: {}", describe_failure(&failure)),
    )
}

/// Permission probe failure or timeout → `environment` / `materials-not-readonly`.
pub fn permission_error(failure: CommandFailure) -> StageError {
    StageError::new(
        Stage::Environment,
        ErrorCode::MaterialsNotReadonly,
        format!(
            "materials read-only verification failed: {}",
            describe_failure(&failure)
        ),
    )
}

/// Builds the `sh -c` script that verifies `grading_root` rejects writes.
///
/// The script exits with [`MATERIALS_PROBE_WRITABLE`] on a successful write,
/// [`MATERIALS_PROBE_WRITE_DENIED`] when every path rejects writes,
/// [`MATERIALS_PROBE_ROOT_MISSING`] when the root is absent and
/// [`MATERIALS_PROBE_TOOL_ERROR`] when a probe tool is missing or fails, so an
/// incomplete probe is never mistaken for a rejected write. A missing `touch`
/// or `find` is detected up front instead of being read as a denial.
pub fn materials_probe_script(grading_root: &str) -> String {
    let root = grading_root.trim_end_matches('/');
    let probe = format!("{root}/.write-probe");
    format!(
        "if [ ! -d {root} ]; then exit {MATERIALS_PROBE_ROOT_MISSING}; fi; \
         command -v touch >/dev/null 2>&1 || exit {MATERIALS_PROBE_TOOL_ERROR}; \
         if touch {probe} 2>/dev/null; then exit {MATERIALS_PROBE_WRITABLE}; fi; \
         command -v find >/dev/null 2>&1 || exit {MATERIALS_PROBE_TOOL_ERROR}; \
         found=$(find {root} -writable -print -quit 2>/dev/null) || exit {MATERIALS_PROBE_TOOL_ERROR}; \
         [ -n \"$found\" ] && exit {MATERIALS_PROBE_WRITABLE}; \
         exit {MATERIALS_PROBE_WRITE_DENIED}"
    )
}

/// Maps a materials probe status to "the write was denied".
///
/// [`MATERIALS_PROBE_WRITABLE`] is a breach (`Ok(false)`) and
/// [`MATERIALS_PROBE_WRITE_DENIED`] is `Ok(true)`. A root that is missing or a
/// probe tool that failed cannot decide the question, so both are an
/// `environment` / `materials-not-readonly` error that names the incomplete
/// probe; every other status keeps the infrastructure failure path.
pub fn map_materials_probe_status(status: Option<i32>) -> Result<bool> {
    match status {
        Some(MATERIALS_PROBE_WRITABLE) => Ok(false),
        Some(MATERIALS_PROBE_WRITE_DENIED) => Ok(true),
        Some(code @ (MATERIALS_PROBE_ROOT_MISSING | MATERIALS_PROBE_TOOL_ERROR)) => {
            Err(StageError::new(
                Stage::Environment,
                ErrorCode::MaterialsNotReadonly,
                format!(
                    "materials read-only probe could not complete (exit {code}): \
                     {GRADING_ROOT} is missing or find/touch failed"
                ),
            ))
        }
        other => Err(permission_error(CommandFailure::Failed {
            status: other,
            stderr: "the probe returned no usable status".to_string(),
        })),
    }
}

/// Result file read failure or timeout → `grading-incomplete` / `result-read-timeout`.
pub fn result_read_error(failure: CommandFailure) -> StageError {
    StageError::new(
        Stage::GradingIncomplete,
        ErrorCode::ResultReadTimeout,
        format!("result file read failed: {}", describe_failure(&failure)),
    )
}

/// Container creation request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerSpec {
    pub image: String,
    pub platform: String,
    /// Command appended after the image reference.
    pub command: Vec<String>,
}

impl ContainerSpec {
    pub fn new(image: impl Into<String>) -> Self {
        Self {
            image: image.into(),
            platform: PLATFORM_LINUX_AMD64.to_string(),
            command: Vec::new(),
        }
    }

    pub fn with_command(mut self, command: impl IntoIterator<Item = String>) -> Self {
        self.command = command.into_iter().collect();
        self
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

/// Failure of a runtime-user file write, mapped to the stable tool codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteFileFailure {
    /// The container-side `realpath` escaped `/workspace/repo`.
    PathOutsideWorkspace(String),
    /// The container-side `sha256sum` disagreed with the host digest.
    VerifyFailed { expected: String, actual: String },
    /// The write command itself could not run.
    Environment(String),
    /// The write did not finish inside the deadline the caller allowed.
    TimedOut,
}

/// One recorded `write_file` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteCall {
    pub path: String,
    pub contents: Vec<u8>,
    /// Deadline budget the caller allowed for the write.
    pub timeout: Duration,
}

/// Full `docker exec -i` argument vector for a runtime-user write.
pub fn write_file_exec_args(container_id: &str, dest: &str) -> Vec<String> {
    let mut args = vec![
        "exec".to_string(),
        "-i".to_string(),
        "-u".to_string(),
        RUNTIME_USER.to_string(),
        container_id.to_string(),
    ];
    args.extend(write_file_command(dest));
    args
}

/// Command that resolves `dest` as the runtime user before writing.
pub fn realpath_command(dest: &str) -> Vec<String> {
    vec![
        "sh".to_string(),
        "-c".to_string(),
        "realpath -m -- \"$1\"".to_string(),
        "sh".to_string(),
        dest.to_string(),
    ]
}

/// Command that writes stdin to `dest` as the runtime user and prints the
/// resulting `sha256sum`. It deliberately avoids `chown` and never relies on
/// a capability removed by `--cap-drop ALL`.
pub fn write_file_command(dest: &str) -> Vec<String> {
    vec![
        "sh".to_string(),
        "-c".to_string(),
        "set -e; d=$(dirname -- \"$1\"); mkdir -p -- \"$d\"; umask 022; \
         cat > \"$1\"; sha256sum -- \"$1\""
            .to_string(),
        "sh".to_string(),
        dest.to_string(),
    ]
}

/// Docker identity recorded with container-based stages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DockerEnvironment {
    pub context: Option<String>,
    pub server_version: Option<String>,
}

/// Container operations used by the grading orchestrator.
///
/// [`FakeRunner`] implements this deterministically for tests; the Docker CLI
/// implementation is added in T014.
pub trait ContainerRunner {
    fn inspect_image(&self, reference: &str) -> std::result::Result<ImageInspect, CommandFailure>;

    /// Docker context and server version for the record's `environment`.
    ///
    /// The default reports both as unknown so deterministic test doubles need
    /// no Docker engine.
    fn environment(&self) -> DockerEnvironment {
        DockerEnvironment::default()
    }

    fn start(&self, spec: &ContainerSpec) -> std::result::Result<ContainerId, CommandFailure>;

    /// Probes `<workspace>/.ready` and workspace writability as [`RUNTIME_USER`].
    fn probe_workspace(
        &self,
        container: &ContainerId,
    ) -> std::result::Result<ProbeReport, CommandFailure>;

    /// Attempts a write inside `root` as [`RUNTIME_USER`].
    ///
    /// `Ok(true)` means the write was rejected (the tree is read-only). A
    /// probe that could not complete is an error, never `Ok`.
    fn materials_write_denied(
        &self,
        container: &ContainerId,
        root: &str,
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
        timeout: Duration,
    ) -> std::result::Result<ExecOutput, CommandFailure>;

    /// Runs `command` as root inside the container.
    ///
    /// Only used to seal copied `/grading` materials (`chmod -R a-w`), which
    /// `docker cp` writes as root with host ownership and modes. Graded code
    /// itself never runs as root.
    fn exec_as_root(
        &self,
        container: &ContainerId,
        command: &[String],
        timeout: Duration,
    ) -> std::result::Result<ExecOutput, CommandFailure>;

    fn read_file(
        &self,
        container: &ContainerId,
        path: &str,
    ) -> std::result::Result<Vec<u8>, CommandFailure>;

    /// Writes contents to path as [RUNTIME_USER].
    ///
    /// `docker cp` would create the file as root, and `--cap-drop ALL`
    /// removes `CAP_CHOWN`, so the bytes must arrive through the runtime
    /// user's stdin; the write is verified with an in-container `sha256sum`.
    fn write_file(
        &self,
        _container: &ContainerId,
        _path: &str,
        _contents: &[u8],
        _timeout: Duration,
    ) -> std::result::Result<(), WriteFileFailure> {
        Err(WriteFileFailure::Environment(
            "write_file not implemented".to_string(),
        ))
    }

    /// Reports whether the container still exists.
    ///
    /// Only an explicit "no such container" answer becomes `Ok(false)`;
    /// daemon and transport failures stay errors so cleanup can never be
    /// claimed without evidence.
    fn container_exists(
        &self,
        _container: &ContainerId,
    ) -> std::result::Result<bool, CommandFailure> {
        Ok(false)
    }

    fn remove(&self, container: &ContainerId) -> std::result::Result<(), CommandFailure>;
}

/// Polls [`ContainerRunner::probe_workspace`] until the container is ready or
/// `deadline` elapses.
///
/// Probe failure/timeout → `readiness_error`; deadline without a ready report
/// → `environment` / `readiness-timeout`.
pub fn wait_ready(
    runner: &dyn ContainerRunner,
    container: &ContainerId,
    deadline: Duration,
) -> Result<ProbeReport> {
    let started = Instant::now();
    loop {
        match runner.probe_workspace(container) {
            Ok(report) if report.ready() => return Ok(report),
            Ok(_) => {}
            Err(failure) => return Err(readiness_error(failure)),
        }
        let elapsed = started.elapsed();
        if elapsed >= deadline {
            return Err(StageError::new(
                Stage::Environment,
                ErrorCode::ReadinessTimeout,
                format!("workspace was not ready within {}s", deadline.as_secs_f32()),
            ));
        }
        thread::sleep(POLL_INTERVAL.min(deadline - elapsed));
    }
}

/// Makes every copied entry in [`GRADING_ROOT`] and [`INPUTS_ROOT`] read-only
/// for the grading user.
///
/// `docker cp` copies host ownership and modes, so the copied bundle, patch
/// and materials may still be writable by their owner. The recursive `a-w`
/// is applied as root and bounded by the copy deadline; failure or timeout →
/// `environment` / `materials-not-readonly`.
pub fn seal_materials(runner: &dyn ContainerRunner, container: &ContainerId) -> Result<()> {
    let command = vec![
        "chmod".to_string(),
        "-R".to_string(),
        "a-w".to_string(),
        GRADING_ROOT.to_string(),
        INPUTS_ROOT.to_string(),
    ];
    match runner.exec_as_root(container, &command, timeout_for(TimeoutPhase::Copy)) {
        Ok(output) if output.status == 0 => Ok(()),
        Ok(output) => Err(StageError::new(
            Stage::Environment,
            ErrorCode::MaterialsNotReadonly,
            format!(
                "chmod -R a-w {GRADING_ROOT} {INPUTS_ROOT} exited {}",
                output.status
            ),
        )),
        Err(failure) => Err(permission_error(failure)),
    }
}

/// Verifies [`GRADING_ROOT`] and [`INPUTS_ROOT`] reject writes from the
/// grading user.
///
/// A successful write → `environment` / `materials-not-readonly`;
/// probe failure/timeout → `permission_error`.
pub fn verify_materials_readonly(
    runner: &dyn ContainerRunner,
    container: &ContainerId,
) -> Result<()> {
    for root in [GRADING_ROOT, INPUTS_ROOT] {
        match runner.materials_write_denied(container, root) {
            Ok(true) => {}
            Ok(false) => {
                return Err(StageError::new(
                    Stage::Environment,
                    ErrorCode::MaterialsNotReadonly,
                    format!("{RUNTIME_USER} can write inside {root}"),
                ))
            }
            Err(failure) => return Err(permission_error(failure)),
        }
    }
    Ok(())
}

/// Builds the `docker run` argument vector.
///
/// Must begin with `run`, include `--pull=never`, include `--platform` followed
/// by `linux/amd64`, and end with the image reference.
pub fn run_args(spec: &ContainerSpec) -> Vec<String> {
    let mut args: Vec<String> = [
        "run",
        "-d",
        "--pull=never",
        "--platform",
        spec.platform.as_str(),
        "--network",
        "none",
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        spec.image.as_str(),
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    args.extend(spec.command.iter().cloned());
    args
}

/// One recorded [`ContainerRunner::copy_in`] request.
///
/// The staging directory is removed once grading returns, so the source
/// contents are captured at copy time: `bytes` for a file and
/// `directory_digest` for a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyInCall {
    pub host: PathBuf,
    pub dest: String,
    pub is_dir: bool,
    pub bytes: Option<Vec<u8>>,
    pub directory_digest: Option<String>,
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
    /// When set, the materials probe reports this scripted status instead of
    /// `materials_writable`, through the same mapping as the Docker CLI.
    pub materials_probe_status: Option<i32>,
    pub failure: Option<FakeFailure>,
    /// Container identifier handed out by [`ContainerRunner::start`].
    pub container_id: String,
    /// Bytes served by [`ContainerRunner::read_file`].
    pub result_bytes: Vec<u8>,
    /// Replies for [`ContainerRunner::exec`], matched on the joined command.
    pub exec_script: Vec<FakeExec>,
    /// Which scripted replies were already consumed.
    pub exec_used: Rc<RefCell<Vec<bool>>>,
    /// Every joined `exec` command, in order.
    pub exec_log: Rc<RefCell<Vec<String>>>,
    /// Every [`ContainerRunner::write_file`] request, in order.
    pub writes: Rc<RefCell<Vec<WriteCall>>>,
    /// When set, [`ContainerRunner::write_file`] fails this way.
    pub write_failure: Option<WriteFileFailure>,
    /// Whether the container still exists after `remove`.
    pub container_exists_after_remove: bool,
    /// Every [`ContainerRunner::copy_in`] request, in order.
    pub copied: Rc<RefCell<Vec<CopyInCall>>>,
    /// Fault injection: when set, a directory with this name is created inside
    /// the run directory as soon as the baseline bundle is copied, which makes
    /// the host-side write of that artifact fail.
    pub block_artifact: Option<String>,
}

/// One scripted [`ContainerRunner::exec`] reply.
///
/// The first entry whose `contains` substring appears in the space-joined
/// command wins. Unmatched commands exit 0 with empty output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeExec {
    pub contains: String,
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    /// A once reply is consumed after its first match.
    pub once: bool,
}

impl FakeExec {
    /// Exit 0 with no output.
    pub fn success(contains: impl Into<String>) -> Self {
        Self {
            contains: contains.into(),
            status: 0,
            stdout: String::new(),
            stderr: String::new(),
            timed_out: false,
            once: false,
        }
    }

    /// Exit 0 with `stdout`.
    pub fn stdout(contains: impl Into<String>, stdout: impl Into<String>) -> Self {
        Self {
            stdout: stdout.into(),
            ..Self::success(contains)
        }
    }

    /// Exit with `status`.
    pub fn status(contains: impl Into<String>, status: i32) -> Self {
        Self {
            status,
            ..Self::success(contains)
        }
    }

    /// Exit with `status` while still writing `stdout`, consumed after the
    /// first match. Used to model a command that fails after printing.
    pub fn failing_stdout_once(
        contains: impl Into<String>,
        stdout: impl Into<String>,
        status: i32,
    ) -> Self {
        Self {
            status,
            ..Self::stdout(contains, stdout)
        }
        .once()
    }

    /// Command exceeded its deadline and was killed.
    pub fn timed_out(contains: impl Into<String>) -> Self {
        Self {
            timed_out: true,
            ..Self::success(contains)
        }
    }

    /// Consumes this reply after the first match.
    pub fn once(mut self) -> Self {
        self.once = true;
        self
    }

    /// Exit 0 with `stdout`, consumed after the first match.
    pub fn stdout_once(contains: impl Into<String>, stdout: impl Into<String>) -> Self {
        Self::stdout(contains, stdout).once()
    }

    /// Exit with `status`, consumed after the first match.
    pub fn status_once(contains: impl Into<String>, status: i32) -> Self {
        Self::status(contains, status).once()
    }

    /// Time out, consumed after the first match.
    pub fn timed_out_once(contains: impl Into<String>) -> Self {
        Self::timed_out(contains).once()
    }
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
    /// Every `exec` fails the way a broken Docker transport does.
    Exec,
}

impl FakeRunner {
    /// Ready container with read-only materials and a known image.
    pub fn ready() -> Self {
        Self {
            image: Some(default_image()),
            ready_file: true,
            workspace_writable: true,
            materials_writable: false,
            materials_probe_status: None,
            failure: None,
            container_id: "fake-container".to_string(),
            result_bytes: Vec::new(),
            exec_script: Vec::new(),
            exec_used: Rc::new(RefCell::new(Vec::new())),
            exec_log: Rc::new(RefCell::new(Vec::new())),
            writes: Rc::new(RefCell::new(Vec::new())),
            write_failure: None,
            container_exists_after_remove: false,
            copied: Rc::new(RefCell::new(Vec::new())),
            block_artifact: None,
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

    /// Overrides the container identifier returned by `start`.
    pub fn with_container_id(mut self, container_id: impl Into<String>) -> Self {
        self.container_id = container_id.into();
        self
    }

    /// Sets the bytes served by `read_file`.
    pub fn with_result_bytes(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.result_bytes = bytes.into();
        self
    }

    /// Appends a scripted `exec` reply.
    pub fn with_exec(mut self, reply: FakeExec) -> Self {
        self.exec_script.push(reply);
        self
    }

    /// Makes [`ContainerRunner::write_file`] fail this way.
    pub fn with_write_failure(mut self, failure: WriteFileFailure) -> Self {
        self.write_failure = Some(failure);
        self
    }

    /// Leaves the container present when cleanup verifies its removal.
    pub fn with_container_present_after_remove(mut self) -> Self {
        self.container_exists_after_remove = true;
        self
    }

    /// Fault injection: block the host-side write of `artifact` inside the run
    /// directory that owns the next baseline bundle.
    pub fn with_blocked_artifact(mut self, artifact: impl Into<String>) -> Self {
        self.block_artifact = Some(artifact.into());
        self
    }

    /// Every recorded `write_file` request, in order.
    pub fn written_files(&self) -> Vec<WriteCall> {
        self.writes.borrow().clone()
    }

    /// Every joined `exec` command, in order.
    pub fn exec_commands(&self) -> Vec<String> {
        self.exec_log.borrow().clone()
    }

    /// Every recorded `copy_in` request, in order.
    pub fn copied_inputs(&self) -> Vec<CopyInCall> {
        self.copied.borrow().clone()
    }

    fn fake_exec(&self, command: &[String]) -> std::result::Result<ExecOutput, CommandFailure> {
        let joined = command.join(" ");
        self.exec_log.borrow_mut().push(joined.clone());
        if self.failure == Some(FakeFailure::Exec) {
            return Err(CommandFailure::Failed {
                status: Some(1),
                stderr: "exec transport failed".to_string(),
            });
        }
        let mut used = self.exec_used.borrow_mut();
        used.resize(self.exec_script.len(), false);
        let selected = self
            .exec_script
            .iter()
            .enumerate()
            .find(|(index, reply)| !used[*index] && joined.contains(&reply.contains))
            .map(|(index, reply)| (index, reply.clone()));
        match selected {
            Some((index, reply)) => {
                if reply.once {
                    used[index] = true;
                }
                if reply.timed_out {
                    Err(CommandFailure::TimedOut)
                } else {
                    Ok(ExecOutput {
                        status: reply.status,
                        stdout: reply.stdout,
                        stderr: reply.stderr,
                    })
                }
            }
            None => {
                if joined.contains("realpath -m --") {
                    let resolved = command
                        .last()
                        .cloned()
                        .unwrap_or_else(|| "/workspace/repo/file".to_string());
                    return Ok(ExecOutput {
                        status: 0,
                        stdout: format!("{resolved}\n"),
                        stderr: String::new(),
                    });
                }
                Ok(ExecOutput {
                    status: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
        }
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

    fn environment(&self) -> DockerEnvironment {
        DockerEnvironment {
            context: Some("fake-context".to_string()),
            server_version: Some("fake-server".to_string()),
        }
    }

    fn start(&self, _spec: &ContainerSpec) -> std::result::Result<ContainerId, CommandFailure> {
        match self.failure {
            Some(FakeFailure::Start) => Err(CommandFailure::TimedOut),
            _ => Ok(ContainerId(self.container_id.clone())),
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
        root: &str,
    ) -> std::result::Result<bool, CommandFailure> {
        match self.failure {
            Some(FakeFailure::Permission) => Err(CommandFailure::TimedOut),
            // A scripted status goes through the CLI's mapping, so a probe
            // that could not complete surfaces as an error rather than a pass.
            _ if self.materials_probe_status.is_some() => {
                map_materials_probe_status(self.materials_probe_status)
                    .map_err(|error| probe_failure(self.materials_probe_status, error))
            }
            // Only the materials root carries the scripted breach; the
            // transport root is always sealed.
            _ => Ok(!(self.materials_writable && root == GRADING_ROOT)),
        }
    }

    fn copy_in(
        &self,
        _container: &ContainerId,
        host: &Path,
        dest: &str,
    ) -> std::result::Result<(), CommandFailure> {
        let is_dir = host.is_dir();
        if let Some(artifact) = &self.block_artifact {
            // `<run_dir>/.staging/baseline.bundle` -> `<run_dir>`
            if let Some(run_dir) = host.parent().and_then(Path::parent) {
                let _ = std::fs::create_dir_all(run_dir.join(artifact));
            }
        }
        self.copied.borrow_mut().push(CopyInCall {
            host: host.to_path_buf(),
            dest: dest.to_string(),
            is_dir,
            bytes: if is_dir {
                None
            } else {
                std::fs::read(host).ok()
            },
            directory_digest: if is_dir {
                crate::digest::materials_digest(host).ok()
            } else {
                None
            },
        });
        match self.failure {
            Some(FakeFailure::Copy) => Err(CommandFailure::TimedOut),
            _ => Ok(()),
        }
    }

    fn exec(
        &self,
        _container: &ContainerId,
        command: &[String],
        _timeout: Duration,
    ) -> std::result::Result<ExecOutput, CommandFailure> {
        self.fake_exec(command)
    }

    fn exec_as_root(
        &self,
        _container: &ContainerId,
        command: &[String],
        _timeout: Duration,
    ) -> std::result::Result<ExecOutput, CommandFailure> {
        self.fake_exec(command)
    }

    fn read_file(
        &self,
        _container: &ContainerId,
        _path: &str,
    ) -> std::result::Result<Vec<u8>, CommandFailure> {
        match self.failure {
            Some(FakeFailure::ResultRead) => Err(CommandFailure::TimedOut),
            _ => Ok(self.result_bytes.clone()),
        }
    }

    fn write_file(
        &self,
        _container: &ContainerId,
        path: &str,
        contents: &[u8],
        timeout: Duration,
    ) -> std::result::Result<(), WriteFileFailure> {
        self.writes.borrow_mut().push(WriteCall {
            path: path.to_string(),
            contents: contents.to_vec(),
            timeout,
        });
        match &self.write_failure {
            Some(failure) => Err(failure.clone()),
            None => Ok(()),
        }
    }

    fn container_exists(
        &self,
        _container: &ContainerId,
    ) -> std::result::Result<bool, CommandFailure> {
        match self.failure {
            Some(FakeFailure::Cleanup) => Err(CommandFailure::Failed {
                status: Some(1),
                stderr: "inspect failed".to_string(),
            }),
            _ => Ok(self.container_exists_after_remove),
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

/// Docker CLI implementation of [`ContainerRunner`].
///
/// Every child process is bounded by the deadline handed in by the caller; a
/// timed-out child is killed before the failure is reported.
#[derive(Debug, Clone)]
pub struct DockerCli {
    pub binary: String,
    pub workspace: String,
    pub grading_root: String,
    pub inputs_root: String,
}

impl DockerCli {
    pub fn new() -> Self {
        Self {
            binary: "docker".to_string(),
            workspace: WORKSPACE_ROOT.to_string(),
            grading_root: GRADING_ROOT.to_string(),
            inputs_root: INPUTS_ROOT.to_string(),
        }
    }

    pub fn with_binary(mut self, binary: impl Into<String>) -> Self {
        self.binary = binary.into();
        self
    }

    pub fn with_workspace(mut self, workspace: impl Into<String>) -> Self {
        self.workspace = workspace.into();
        self
    }

    fn bootstrap_command(&self) -> Vec<String> {
        let workspace = self.workspace.trim_end_matches('/');
        let grading = self.grading_root.trim_end_matches('/');
        let inputs = self.inputs_root.trim_end_matches('/');
        vec![
            "sh".to_string(),
            "-c".to_string(),
            format!(
                "set -e; mkdir -p {workspace} {grading} {inputs}; chmod 777 {workspace}; \
                 touch {workspace}/{READY_FILE}; chmod -R a-w {grading} {inputs}; \
                 exec sleep infinity"
            ),
        ]
    }

    /// Runs `command` as [`RUNTIME_USER`] and returns its captured output,
    /// including non-zero exit statuses.
    pub fn exec_with_timeout(
        &self,
        container: &ContainerId,
        command: &[String],
        timeout: Duration,
    ) -> std::result::Result<ExecOutput, CommandFailure> {
        let raw = self.run_raw(&self.exec_args(container, command), timeout)?;
        if is_exec_infrastructure_status(raw.status) {
            return Err(raw_into_failure(raw));
        }
        Ok(ExecOutput {
            status: raw.status.unwrap_or(-1),
            stdout: String::from_utf8_lossy(&raw.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&raw.stderr).into_owned(),
        })
    }

    fn exec_args(&self, container: &ContainerId, command: &[String]) -> Vec<String> {
        self.exec_args_as(RUNTIME_USER, container, command)
    }

    fn exec_args_as(&self, user: &str, container: &ContainerId, command: &[String]) -> Vec<String> {
        let mut args = vec![
            "exec".to_string(),
            "-u".to_string(),
            user.to_string(),
            container.0.clone(),
        ];
        args.extend(command.iter().cloned());
        args
    }

    fn exec_status(
        &self,
        container: &ContainerId,
        command: &[String],
        timeout: Duration,
    ) -> std::result::Result<Option<i32>, CommandFailure> {
        let raw = self.run_raw(&self.exec_args(container, command), timeout)?;
        if is_exec_infrastructure_status(raw.status) {
            return Err(raw_into_failure(raw));
        }
        Ok(raw.status)
    }

    fn checked(
        &self,
        args: &[String],
        timeout: Duration,
    ) -> std::result::Result<RawOutput, CommandFailure> {
        let raw = self.run_raw(args, timeout)?;
        if raw.status == Some(0) {
            Ok(raw)
        } else {
            Err(raw_into_failure(raw))
        }
    }

    fn run_raw(
        &self,
        args: &[String],
        timeout: Duration,
    ) -> std::result::Result<RawOutput, CommandFailure> {
        self.run_raw_inner(args, None, timeout)
    }

    fn run_raw_with_stdin(
        &self,
        args: &[String],
        stdin: &[u8],
        timeout: Duration,
    ) -> std::result::Result<RawOutput, CommandFailure> {
        self.run_raw_inner(args, Some(stdin.to_vec()), timeout)
    }

    fn run_raw_inner(
        &self,
        args: &[String],
        stdin: Option<Vec<u8>>,
        timeout: Duration,
    ) -> std::result::Result<RawOutput, CommandFailure> {
        let mut child = Command::new(&self.binary)
            .args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    CommandFailure::Missing(self.binary.clone())
                } else {
                    CommandFailure::Missing(format!("{}: {error}", self.binary))
                }
            })?;

        if let Some(bytes) = stdin {
            let mut pipe = child.stdin.take().expect("stdin is piped");
            thread::spawn(move || {
                let _ = pipe.write_all(&bytes);
            });
        }

        let mut stdout_pipe = child.stdout.take().expect("stdout is piped");
        let mut stderr_pipe = child.stderr.take().expect("stderr is piped");
        let stdout_reader = thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = stdout_pipe.read_to_end(&mut buffer);
            buffer
        });
        let stderr_reader = thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = stderr_pipe.read_to_end(&mut buffer);
            buffer
        });

        let started = Instant::now();
        let mut exit_status = None;
        let mut timed_out = false;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_status = Some(status);
                    break;
                }
                Ok(None) => {}
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(CommandFailure::Failed {
                        status: None,
                        stderr: error.to_string(),
                    });
                }
            }
            let elapsed = started.elapsed();
            if elapsed >= timeout {
                let _ = child.kill();
                let _ = child.wait();
                timed_out = true;
                break;
            }
            thread::sleep(POLL_INTERVAL.min(timeout - elapsed));
        }

        let stdout = stdout_reader.join().unwrap_or_default();
        let stderr = stderr_reader.join().unwrap_or_default();
        if timed_out {
            return Err(CommandFailure::TimedOut);
        }
        Ok(RawOutput {
            status: exit_status.and_then(|status| status.code()),
            stdout,
            stderr,
        })
    }
}

impl Default for DockerCli {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug)]
struct RawOutput {
    status: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn raw_into_failure(raw: RawOutput) -> CommandFailure {
    CommandFailure::Failed {
        status: raw.status,
        stderr: String::from_utf8_lossy(&raw.stderr).trim().to_string(),
    }
}

/// Carries a probe status error's message into the runner failure.
fn probe_failure(status: Option<i32>, error: StageError) -> CommandFailure {
    CommandFailure::Failed {
        status,
        stderr: error.message,
    }
}

fn is_exec_infrastructure_status(status: Option<i32>) -> bool {
    matches!(status, Some(125..=127))
}

fn trimmed(bytes: &[u8]) -> Option<String> {
    let value = String::from_utf8_lossy(bytes).trim().to_string();
    (!value.is_empty()).then_some(value)
}

impl ContainerRunner for DockerCli {
    fn environment(&self) -> DockerEnvironment {
        let context = self
            .checked(&["context".to_string(), "show".to_string()], COPY_TIMEOUT)
            .ok()
            .and_then(|raw| trimmed(&raw.stdout));
        let server_version = self
            .checked(
                &[
                    "info".to_string(),
                    "--format".to_string(),
                    "{{.ServerVersion}}".to_string(),
                ],
                COPY_TIMEOUT,
            )
            .ok()
            .and_then(|raw| trimmed(&raw.stdout));
        DockerEnvironment {
            context,
            server_version,
        }
    }

    fn inspect_image(&self, reference: &str) -> std::result::Result<ImageInspect, CommandFailure> {
        let args = vec![
            "image".to_string(),
            "inspect".to_string(),
            reference.to_string(),
            "--format".to_string(),
            "{{.Id}} {{json .RepoDigests}} {{.Os}}/{{.Architecture}}".to_string(),
        ];
        let raw = self.checked(&args, COPY_TIMEOUT)?;
        parse_image_inspect(&String::from_utf8_lossy(&raw.stdout)).map_err(|error| {
            CommandFailure::Failed {
                status: raw.status,
                stderr: error.message,
            }
        })
    }

    fn start(&self, spec: &ContainerSpec) -> std::result::Result<ContainerId, CommandFailure> {
        let spec = if spec.command.is_empty() {
            spec.clone().with_command(self.bootstrap_command())
        } else {
            spec.clone()
        };
        let raw = self.checked(&run_args(&spec), START_TIMEOUT)?;
        let id = String::from_utf8_lossy(&raw.stdout).trim().to_string();
        if id.is_empty() {
            return Err(CommandFailure::Failed {
                status: raw.status,
                stderr: "docker run returned no container id".to_string(),
            });
        }
        Ok(ContainerId(id))
    }

    fn probe_workspace(
        &self,
        container: &ContainerId,
    ) -> std::result::Result<ProbeReport, CommandFailure> {
        let workspace = self.workspace.trim_end_matches('/');
        let script = format!("test -f {workspace}/{READY_FILE} && test -w {workspace}");
        let ready = self.exec_status(
            container,
            &["sh".to_string(), "-c".to_string(), script],
            READINESS_TIMEOUT,
        )? == Some(0);
        Ok(ProbeReport {
            ready_file: ready,
            writable: ready,
        })
    }

    fn materials_write_denied(
        &self,
        container: &ContainerId,
        root: &str,
    ) -> std::result::Result<bool, CommandFailure> {
        let script = materials_probe_script(root);
        let raw = self.run_raw(
            &self.exec_args(container, &["sh".to_string(), "-c".to_string(), script]),
            PERMISSION_TIMEOUT,
        )?;
        match raw.status {
            Some(
                code @ (MATERIALS_PROBE_WRITABLE
                | MATERIALS_PROBE_WRITE_DENIED
                | MATERIALS_PROBE_ROOT_MISSING
                | MATERIALS_PROBE_TOOL_ERROR),
            ) => map_materials_probe_status(Some(code))
                .map_err(|error| probe_failure(Some(code), error)),
            _ => Err(raw_into_failure(raw)),
        }
    }

    fn copy_in(
        &self,
        container: &ContainerId,
        host: &Path,
        dest: &str,
    ) -> std::result::Result<(), CommandFailure> {
        let args = vec![
            "cp".to_string(),
            host.to_string_lossy().into_owned(),
            format!("{}:{dest}", container.0),
        ];
        self.checked(&args, COPY_TIMEOUT).map(|_| ())
    }

    fn exec(
        &self,
        container: &ContainerId,
        command: &[String],
        timeout: Duration,
    ) -> std::result::Result<ExecOutput, CommandFailure> {
        self.exec_with_timeout(container, command, timeout)
    }

    fn exec_as_root(
        &self,
        container: &ContainerId,
        command: &[String],
        timeout: Duration,
    ) -> std::result::Result<ExecOutput, CommandFailure> {
        let raw = self.run_raw(&self.exec_args_as("0", container, command), timeout)?;
        if is_exec_infrastructure_status(raw.status) {
            return Err(raw_into_failure(raw));
        }
        Ok(ExecOutput {
            status: raw.status.unwrap_or(-1),
            stdout: String::from_utf8_lossy(&raw.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&raw.stderr).into_owned(),
        })
    }

    fn read_file(
        &self,
        container: &ContainerId,
        path: &str,
    ) -> std::result::Result<Vec<u8>, CommandFailure> {
        let raw = self.checked(
            &self.exec_args(container, &["cat".to_string(), path.to_string()]),
            RESULT_READ_TIMEOUT,
        )?;
        Ok(raw.stdout)
    }

    fn write_file(
        &self,
        container: &ContainerId,
        path: &str,
        contents: &[u8],
        timeout: Duration,
    ) -> std::result::Result<(), WriteFileFailure> {
        // Both the second resolve and the write share one deadline so a slow
        // daemon cannot spend more than the caller allowed.
        let deadline = Instant::now() + timeout;
        let first = deadline.saturating_duration_since(Instant::now());
        if first.is_zero() {
            return Err(WriteFileFailure::TimedOut);
        }
        let resolved = self
            .run_raw(&self.exec_args(container, &realpath_command(path)), first)
            .map_err(|failure| match failure {
                CommandFailure::TimedOut => WriteFileFailure::TimedOut,
                failure => WriteFileFailure::Environment(format!(
                    "realpath failed: {}",
                    describe_failure(&failure)
                )),
            })?;
        let resolved_path = String::from_utf8_lossy(&resolved.stdout).trim().to_string();
        if resolved.status != Some(0) || !resolved_path.starts_with("/workspace/repo/") {
            return Err(WriteFileFailure::PathOutsideWorkspace(format!(
                "realpath {:?} resolved to {:?}",
                path, resolved_path
            )));
        }
        let args = write_file_exec_args(&container.0, path);
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(WriteFileFailure::TimedOut);
        }
        let raw = self
            .run_raw_with_stdin(&args, contents, remaining)
            .map_err(|failure| match failure {
                CommandFailure::TimedOut => WriteFileFailure::TimedOut,
                failure => WriteFileFailure::Environment(format!(
                    "write failed: {}",
                    describe_failure(&failure)
                )),
            })?;
        if raw.status != Some(0) {
            return Err(WriteFileFailure::Environment(format!(
                "write command exited {:?}: {}",
                raw.status,
                String::from_utf8_lossy(&raw.stderr).trim()
            )));
        }
        let actual = String::from_utf8_lossy(&raw.stdout)
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_string();
        let expected = crate::digest::sha256_digest(contents);
        let expected_hex = expected.trim_start_matches("sha256:");
        if actual != expected_hex {
            return Err(WriteFileFailure::VerifyFailed {
                expected,
                actual: format!("sha256:{actual}"),
            });
        }
        Ok(())
    }

    fn container_exists(
        &self,
        container: &ContainerId,
    ) -> std::result::Result<bool, CommandFailure> {
        let args = vec![
            "inspect".to_string(),
            "--type".to_string(),
            "container".to_string(),
            container.0.clone(),
        ];
        let raw = self.run_raw(&args, CLEANUP_TIMEOUT)?;
        if raw.status == Some(0) {
            return Ok(true);
        }
        let stderr = String::from_utf8_lossy(&raw.stderr);
        if stderr.contains("No such") || stderr.contains("not found") {
            Ok(false)
        } else {
            Err(CommandFailure::Failed {
                status: raw.status,
                stderr: stderr.trim().to_string(),
            })
        }
    }

    fn remove(&self, container: &ContainerId) -> std::result::Result<(), CommandFailure> {
        let args = vec!["rm".to_string(), "-f".to_string(), container.0.clone()];
        self.checked(&args, CLEANUP_TIMEOUT).map(|_| ())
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
    pub fn from_remove(result: std::result::Result<(), CommandFailure>) -> Self {
        match result {
            Ok(()) => Self::removed(),
            Err(failure) => Self::failed(format!(
                "docker rm -f failed: {}",
                describe_failure(&failure)
            )),
        }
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
pub fn apply_cleanup(record: &mut GradeRecord, result: &CleanupResult) {
    record.cleanup = result.to_record();
    if result.attempted && result.container_removed == Some(false) {
        let detail = result
            .message
            .clone()
            .unwrap_or_else(|| "container removal failed".to_string());
        record
            .warnings
            .push(format!("container removal failed: {detail}"));
    }
}
