//! Tool definitions, path rules and the five tool implementations.
//!
//! Contract: `specs/002-agent-run-loop/contracts/model-tools.md` §3.

use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::docker::{
    self, CommandFailure, ContainerId, ContainerRunner, ExecOutput, WriteFileFailure,
};
use crate::error::{ErrorCode, Stage, StageError};
use crate::model::{ToolCall, ToolObservation};
use crate::run_config::ResolvedConfig;
use crate::task::TaskRecord;

/// Repository root inside the execution container.
pub const REPO_ROOT: &str = "/workspace/repo";
/// Cleanup commands get their own fixed grace period.
pub const CLEANUP_TIMEOUT: Duration = Duration::from_secs(30);

/// Stable tool-result codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolError {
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

impl ToolError {
    pub fn as_str(self) -> &'static str {
        match self {
            ToolError::NotFound => "not-found",
            ToolError::NotAFile => "not-a-file",
            ToolError::PathOutsideWorkspace => "path-outside-workspace",
            ToolError::WriteVerifyFailed => "write-verify-failed",
            ToolError::NothingToCommit => "nothing-to-commit",
            ToolError::PathNotAllowed => "path-not-allowed",
            ToolError::InvalidArguments => "invalid-arguments",
            ToolError::UnknownTool => "unknown-tool",
            ToolError::CommitUnconfirmed => "commit-unconfirmed",
        }
    }
}

/// Why a tool stopped before producing a normal result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interrupted {
    ToolTimeout,
    BudgetTimeout,
    StopUnconfirmed,
}

impl Interrupted {
    pub fn as_str(self) -> &'static str {
        match self {
            Interrupted::ToolTimeout => "tool-timeout",
            Interrupted::BudgetTimeout => "budget-timeout",
            Interrupted::StopUnconfirmed => "stop-unconfirmed",
        }
    }
}

/// One executed (or rejected) tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutcome {
    pub input: Value,
    pub ok: bool,
    pub output: String,
    pub truncated: bool,
    pub error_code: Option<ToolError>,
    pub exit_code: Option<i32>,
    pub commit_sha: Option<String>,
    pub commit_pre_head: Option<String>,
    pub interrupted: Option<Interrupted>,
    pub fatal: Option<StageError>,
    pub warnings: Vec<String>,
}

impl ToolOutcome {
    pub fn success(input: Value, output: impl Into<String>) -> Self {
        Self {
            input,
            ok: true,
            output: output.into(),
            truncated: false,
            error_code: None,
            exit_code: None,
            commit_sha: None,
            commit_pre_head: None,
            interrupted: None,
            fatal: None,
            warnings: Vec::new(),
        }
    }

    pub fn failure(input: Value, code: ToolError, output: impl Into<String>) -> Self {
        Self {
            ok: false,
            error_code: Some(code),
            output: output.into(),
            ..Self::success(input, "")
        }
    }

    pub fn fatal(input: Value, interrupted: Interrupted, error: StageError) -> Self {
        Self {
            ok: false,
            output: error.message.clone(),
            interrupted: Some(interrupted),
            fatal: Some(error),
            ..Self::success(input, "")
        }
    }

    pub fn observation(&self) -> ToolObservation {
        ToolObservation {
            ok: self.ok,
            error_code: self.error_code.map(|code| code.as_str().to_string()),
            exit_code: self.exit_code,
            output: self.output.clone(),
        }
    }
}

/// Deterministic boundary used by the loop and by tests.
pub trait ToolExecutor {
    fn execute(&mut self, call: &ToolCall, deadline: Instant) -> ToolOutcome;
    fn last_observation(&self) -> Option<ToolObservation>;
}

/// Validates a tool path lexically.
///
/// The path must be relative to [`REPO_ROOT`], non-empty, free of `.`, `..`
/// and empty segments, and must not enter `.git`.
pub fn validate_path(path: &str) -> std::result::Result<(), ToolError> {
    if path.is_empty() || path.starts_with('/') || path.contains('\\') || path.contains('\0') {
        return Err(ToolError::PathOutsideWorkspace);
    }
    let mut segments = path.split('/');
    let first = segments.next().unwrap_or_default();
    if first.is_empty() || first == "." || first == ".." {
        return Err(ToolError::PathOutsideWorkspace);
    }
    if first == ".git" {
        return Err(ToolError::PathOutsideWorkspace);
    }
    for segment in segments {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(ToolError::PathOutsideWorkspace);
        }
    }
    Ok(())
}

/// Container path for a validated relative path.
pub fn container_path(path: &str) -> String {
    format!("{REPO_ROOT}/{path}")
}

/// Truncates a model-visible output at a UTF-8 boundary.
pub fn truncate_output(output: &str, limit: usize) -> (String, bool) {
    if output.len() <= limit {
        return (output.to_string(), false);
    }
    let mut end = limit;
    while !output.is_char_boundary(end) {
        end -= 1;
    }
    (format!("{}\n[truncated]", &output[..end]), true)
}

enum StepFailure {
    Budget,
    Stop,
    PathOutside(String),
    Environment(String),
}

/// Container-backed implementation of the five tools.
pub struct ContainerToolExecutor<'a> {
    runner: &'a dyn ContainerRunner,
    container: ContainerId,
    config: ResolvedConfig,
    seq: u64,
    last: Option<ToolObservation>,
    warnings: Vec<String>,
}

impl<'a> ContainerToolExecutor<'a> {
    pub fn new(
        runner: &'a dyn ContainerRunner,
        container: ContainerId,
        config: ResolvedConfig,
    ) -> Self {
        Self {
            runner,
            container,
            config,
            seq: 0,
            last: None,
            warnings: Vec::new(),
        }
    }

    pub fn take_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    fn exec_step(
        &self,
        command: &[String],
        cap: Duration,
        deadline: Instant,
    ) -> std::result::Result<ExecOutput, StepFailure> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(StepFailure::Budget);
        }
        let timeout = cap.min(remaining);
        match self.runner.exec(&self.container, command, timeout) {
            Ok(output) => Ok(output),
            Err(CommandFailure::TimedOut) => {
                if remaining <= cap {
                    Err(StepFailure::Budget)
                } else {
                    Err(StepFailure::Stop)
                }
            }
            Err(failure) => Err(StepFailure::Environment(format!("{failure:?}"))),
        }
    }

    fn resolve(&self, path: &str, deadline: Instant) -> std::result::Result<String, StepFailure> {
        let dest = container_path(path);
        let output = self.exec_step(
            &docker::realpath_command(&dest),
            Duration::from_secs(self.config.limits.tool_timeout_seconds),
            deadline,
        )?;
        let resolved = output.stdout.trim().to_string();
        if output.status != 0 || !resolved.starts_with("/workspace/repo/") {
            return Err(StepFailure::PathOutside(format!(
                "{path:?} resolved to {resolved:?}"
            )));
        }
        Ok(resolved)
    }

    fn budget_outcome(&self, input: Value) -> ToolOutcome {
        ToolOutcome {
            ok: false,
            output: "the wall-clock budget is exhausted".to_string(),
            interrupted: Some(Interrupted::BudgetTimeout),
            ..ToolOutcome::success(input, "")
        }
    }

    fn stop_outcome(&self, input: Value) -> ToolOutcome {
        ToolOutcome {
            ok: false,
            output: "the execution group could not be confirmed stopped".to_string(),
            interrupted: Some(Interrupted::StopUnconfirmed),
            fatal: Some(StageError::new(
                Stage::ToolEnvironment,
                ErrorCode::ToolEnvironment,
                "the execution group could not be confirmed stopped",
            )),
            ..ToolOutcome::success(input, "")
        }
    }

    fn environment_outcome(&self, input: Value, message: String) -> ToolOutcome {
        ToolOutcome {
            ok: false,
            output: message.clone(),
            fatal: Some(StageError::new(
                Stage::ToolEnvironment,
                ErrorCode::ToolEnvironment,
                message,
            )),
            ..ToolOutcome::success(input, "")
        }
    }

    fn step_outcome(&self, input: Value, failure: StepFailure) -> ToolOutcome {
        match failure {
            StepFailure::Budget => self.budget_outcome(input),
            StepFailure::Stop => self.stop_outcome(input),
            StepFailure::PathOutside(message) => {
                ToolOutcome::failure(input, ToolError::PathOutsideWorkspace, message)
            }
            StepFailure::Environment(message) => self.environment_outcome(input, message),
        }
    }
}

fn recorded_input(call: &ToolCall) -> Value {
    match serde_json::from_str::<Value>(&call.arguments) {
        Ok(value @ Value::Object(_)) => value,
        _ => json!({ "raw": call.arguments }),
    }
}

#[allow(clippy::result_large_err)]
fn parse_object(call: &ToolCall) -> std::result::Result<Value, ToolOutcome> {
    let value: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
    if !value.is_object() {
        return Err(ToolOutcome::failure(
            json!({ "raw": call.arguments }),
            ToolError::InvalidArguments,
            "arguments must be a JSON object",
        ));
    }
    Ok(value)
}

fn finish(mut outcome: ToolOutcome, limit: usize) -> ToolOutcome {
    let (text, truncated) = truncate_output(&outcome.output, limit);
    outcome.output = text;
    if truncated {
        outcome.truncated = true;
        if !outcome
            .warnings
            .iter()
            .any(|warning| warning == "output-truncated")
        {
            outcome.warnings.push("output-truncated".to_string());
        }
    }
    outcome
}

const MARKER_READER: &str = r#"
p() {
  if [ -e "$1" ]; then printf "1:"; cat -- "$1"; else printf "0:"; fi
}
printf "rc:"; p "$1"; printf "\ndone:"; p "$2"
printf "\ntimeout:"; if [ -e "$3" ]; then printf "1"; else printf "0"; fi
printf "\npgid:"; p "$4"; printf "\n"
"#;

const STOP_PROBE: &str = r#"
pg=$1
[ -n "$pg" ] || exit 4
case "$pg" in *[!0-9]*|0*) exit 4 ;; esac
read_stat() {
  RS_BUF=
  while IFS= read -r RS_LINE; do
    RS_BUF="$RS_BUF$RS_LINE
"
  done 2>/dev/null < "$1" || return 1
  [ -n "$RS_BUF" ] || return 1
  case "$RS_BUF" in *") "*) ;; *) return 2 ;; esac
  RB=${RS_BUF##*") "}
  set -- $RB
  [ -n "$1" ] && [ -n "$3" ] || return 2
  case "$2$3" in *[!0-9]*) return 2 ;; esac
  RS_STATE=$1
  RS_PGRP=$3
  return 0
}
read_stat /proc/self/stat || exit 3
n=0
for f in /proc/[0-9]*/stat; do
  read_stat "$f" || exit 5
  [ "$RS_STATE" = Z ] && continue
  [ "$RS_PGRP" = "$pg" ] || continue
  n=$((n + 1))
done
printf "LIVE %s\n" "$n"
"#;

/// The authoritative process-group probe script (T033 replay).
pub fn stop_probe_script() -> &'static str {
    STOP_PROBE
}

/// The outer and inner wrapper scripts `run_tests` installs.
///
/// Exposed so the acceptance replay can exercise the candidate's own scripts
/// instead of a private copy.
pub fn run_tests_scripts() -> (&'static str, &'static str) {
    (OUTER_WRAPPER, INNER_WRAPPER)
}

/// One row-by-row decision from `contracts/model-tools.md` §3.5.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WrapperDecision {
    /// Row 1: the outer wrapper could not create its markers.
    OuterFailure,
    /// Row 2: the host deadline or `docker exec` itself failed.
    HostFailure,
    /// Row 3: the wrapper never finished writing `.rc`.
    Unfinished,
    /// Row 4: the inner wrapper failed its own self checks.
    InnerSelfCheck,
    /// Row 5: the command could not start.
    CommandMissing(String),
    /// Row 6/7: the command returned before the timer fired.
    Returned { done: String },
    /// Row 8/9: the timer fired; `confirmable` says the markers agree.
    Timed { confirmable: bool },
    /// Row 10: no completion marker and no timer marker.
    ExternalStop,
    /// Row 11: completion and timer markers contradict each other.
    Ambiguous,
}

/// Final verdict for one wrapped execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WrapperVerdict {
    /// Terminate the run as `tool-environment`.
    Environment(&'static str),
    /// Terminate the run as "stop could not be confirmed".
    StopUnconfirmed { contradiction: bool },
    /// The command returned on its own; its status is ordinary feedback.
    Returned { exit_code: i32 },
    /// The timer fired and the group is confirmed stopped.
    TimedOut,
}

/// Classifies the wrapper facts that do not need the process-group probe.
///
/// The table is evaluated top to bottom and the first match wins; rows 6–9
/// need the probe result and are finished by [`resolve_wrapper`].
pub fn classify_wrapper(status: i32, markers: Option<&MarkerState>) -> WrapperDecision {
    if matches!(status, 90 | 91) {
        return WrapperDecision::OuterFailure;
    }
    if status != 0 {
        return WrapperDecision::HostFailure;
    }
    let Some(markers) = markers else {
        return WrapperDecision::Unfinished;
    };
    let Some(rc) = markers.rc.as_deref() else {
        return WrapperDecision::Unfinished;
    };
    if let Some(done) = markers.done.as_deref() {
        if markers.timeout {
            return WrapperDecision::Ambiguous;
        }
        if matches!(done, "126" | "127") {
            return WrapperDecision::CommandMissing(done.to_string());
        }
        // A completion marker that is not an exit status is not evidence of a
        // normal return; never invent an exit code from it.
        if done.parse::<i32>().is_err() {
            return WrapperDecision::Unfinished;
        }
        return WrapperDecision::Returned {
            done: done.to_string(),
        };
    }
    if matches!(rc, "90" | "91") {
        return WrapperDecision::InnerSelfCheck;
    }
    if markers.timeout {
        let confirmable = rc == "137"
            && markers
                .pgid
                .as_deref()
                .and_then(|value| value.parse::<u64>().ok())
                .is_some_and(|value| value > 0);
        return WrapperDecision::Timed { confirmable };
    }
    WrapperDecision::ExternalStop
}

/// Finishes a decision with the process-group probe result.
///
/// `stopped` is `Some(true)` only when the probe reported `LIVE 0`.
pub fn resolve_wrapper(decision: &WrapperDecision, stopped: Option<bool>) -> WrapperVerdict {
    match decision {
        WrapperDecision::OuterFailure => {
            WrapperVerdict::Environment("the wrapper could not establish its markers")
        }
        WrapperDecision::HostFailure => WrapperVerdict::StopUnconfirmed {
            contradiction: false,
        },
        WrapperDecision::Unfinished => WrapperVerdict::StopUnconfirmed {
            contradiction: false,
        },
        WrapperDecision::InnerSelfCheck => {
            WrapperVerdict::Environment("the inner wrapper failed its own checks")
        }
        WrapperDecision::CommandMissing(_) => {
            WrapperVerdict::Environment("the development-test command could not start")
        }
        WrapperDecision::Returned { done } => {
            if stopped == Some(true) {
                WrapperVerdict::Returned {
                    exit_code: done.parse::<i32>().unwrap_or(-1),
                }
            } else {
                WrapperVerdict::StopUnconfirmed {
                    contradiction: false,
                }
            }
        }
        WrapperDecision::Timed { confirmable } => {
            if *confirmable && stopped == Some(true) {
                WrapperVerdict::TimedOut
            } else {
                WrapperVerdict::StopUnconfirmed {
                    contradiction: false,
                }
            }
        }
        WrapperDecision::ExternalStop => WrapperVerdict::StopUnconfirmed {
            contradiction: false,
        },
        WrapperDecision::Ambiguous => WrapperVerdict::StopUnconfirmed {
            contradiction: true,
        },
    }
}

const OUTER_WRAPPER: &str = r#"
rcfile=$1; donefile=$2; pgfile=$3; tofile=$4; statefile=$5; limit=$6; inner=$7; shift 7
rm -f -- "$rcfile" "$donefile" "$pgfile" "$tofile" || exit 90
rm -rf -- "$statefile" || exit 90
setsid sh -c "$inner" runcmd "$donefile" "$pgfile" "$tofile" "$statefile" "$limit" "$@"
printf "%s" "$?" > "$rcfile" || exit 91
"#;

const INNER_WRAPPER: &str = r#"
d=$1; g=$2; t=$3; s=$4; limit=$5; shift 5
read_stat() {
  RS_BUF=
  while IFS= read -r RS_LINE; do
    RS_BUF="$RS_BUF$RS_LINE
"
  done 2>/dev/null < "$1" || return 1
  [ -n "$RS_BUF" ] || return 1
  case "$RS_BUF" in *") "*) ;; *) return 2 ;; esac
  RB=${RS_BUF##*") "}
  set -- $RB
  [ -n "$1" ] && [ -n "$3" ] || return 2
  case "$2$3" in *[!0-9]*) return 2 ;; esac
  RS_STATE=$1
  RS_PPID=$2
  RS_PGRP=$3
  return 0
}
read_stat /proc/self/stat || exit 90
pgid=$RS_PGRP
[ -n "$pgid" ] || exit 90
case "$pgid" in *[!0-9]*|0*) exit 90 ;; esac
printf "%s" "$pgid" > "$g"
reap_group() {
  i=0
  while [ "$i" -lt 20 ]; do
    n=0
    unk=0
    for f in /proc/[0-9]*/stat; do
      read_stat "$f" || { unk=1; continue; }
      [ "$RS_STATE" = Z ] && continue
      [ "$RS_PGRP" = "$pgid" ] || continue
      p=${f#/proc/}
      p=${p%/stat}
      [ "$p" = "$$" ] && continue
      [ "$RS_PPID" = "$$" ] && continue
      kill -KILL "$p" 2>/dev/null
      n=$((n + 1))
    done
    [ "$n" = 0 ] && [ "$unk" = 0 ] && return 0
    sleep 0.05
    i=$((i + 1))
  done
  return 1
}
( sleep "$limit" || exit 0
  mkdir "$s" 2>/dev/null || exit 0
  printf fired > "$t"
  kill -KILL -"$pgid" 2>/dev/null ) &
wd=$!
"$@"; rc=$?
if mkdir "$s" 2>/dev/null; then printf "%s" "$rc" > "$d"; else exit 137; fi
kill "$wd" 2>/dev/null
reap_group
exit "$rc"
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkerState {
    pub rc: Option<String>,
    pub done: Option<String>,
    pub timeout: bool,
    pub pgid: Option<String>,
}

enum MarkerValue {
    Absent,
    Present(String),
}

/// `0:` means the marker file does not exist; `1:<value>` must carry a usable
/// value, otherwise the reader output is treated as unreadable.
fn marker_value(value: &str) -> Option<MarkerValue> {
    if let Some(rest) = value.strip_prefix("0:") {
        return rest.trim().is_empty().then_some(MarkerValue::Absent);
    }
    let rest = value.strip_prefix("1:")?.trim();
    if rest.is_empty() {
        return None;
    }
    Some(MarkerValue::Present(rest.to_string()))
}

fn parse_markers(stdout: &str) -> Option<MarkerState> {
    let mut rc = None;
    let mut done = None;
    let mut timeout = None;
    let mut pgid = None;
    for line in stdout.lines() {
        if let Some(value) = line.strip_prefix("rc:") {
            // `.rc` holds a wait status, so anything but digits is unreadable.
            rc = Some(match marker_value(value)? {
                MarkerValue::Absent => MarkerValue::Absent,
                MarkerValue::Present(text) if text.bytes().all(|byte| byte.is_ascii_digit()) => {
                    MarkerValue::Present(text)
                }
                MarkerValue::Present(_) => return None,
            });
        } else if let Some(value) = line.strip_prefix("done:") {
            done = Some(marker_value(value)?);
        } else if let Some(value) = line.strip_prefix("timeout:") {
            // A marker line without a usable value means the arbitration could
            // not be read; guessing "no timer" would report a normal finish.
            timeout = Some(match value.trim() {
                "1" => true,
                "0" => false,
                _ => return None,
            });
        } else if let Some(value) = line.strip_prefix("pgid:") {
            pgid = Some(marker_value(value)?);
        }
    }
    // The reader emits all four lines unconditionally, so a missing line means
    // its output was cut off and no row of the arbitration can be trusted.
    let rc = rc?;
    let done = done?;
    let timeout = timeout?;
    let pgid = pgid?;
    Some(MarkerState {
        rc: match rc {
            MarkerValue::Absent => None,
            MarkerValue::Present(value) => Some(value),
        },
        done: match done {
            MarkerValue::Absent => None,
            MarkerValue::Present(value) => Some(value),
        },
        timeout,
        pgid: match pgid {
            MarkerValue::Absent => None,
            MarkerValue::Present(value) => Some(value),
        },
    })
}

#[allow(clippy::result_large_err)]
fn string_field<'a>(input: &'a Value, name: &str) -> std::result::Result<&'a str, ToolOutcome> {
    input.get(name).and_then(Value::as_str).ok_or_else(|| {
        ToolOutcome::failure(
            input.clone(),
            ToolError::InvalidArguments,
            format!("missing string argument {name:?}"),
        )
    })
}

fn is_sha(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl ContainerToolExecutor<'_> {
    fn read_file(&self, input: &Value, deadline: Instant) -> ToolOutcome {
        let path = match string_field(input, "path") {
            Ok(path) => path,
            Err(outcome) => return outcome,
        };
        if let Err(code) = validate_path(path) {
            return ToolOutcome::failure(input.clone(), code, "path is outside /workspace/repo");
        }
        let dest = match self.resolve(path, deadline) {
            Ok(dest) => dest,
            Err(failure) => return self.step_outcome(input.clone(), failure),
        };
        let cap = Duration::from_secs(self.config.limits.tool_timeout_seconds);
        let read_limit = self.config.limits.max_file_read_bytes;
        let command = vec![
            "sh".to_string(),
            "-c".to_string(),
            "if [ ! -e \"$1\" ]; then exit 3; fi; if [ ! -f \"$1\" ]; then exit 4; fi; \
             head -c \"$2\" -- \"$1\""
                .to_string(),
            "sh".to_string(),
            dest,
            (read_limit + 1).to_string(),
        ];
        let output = match self.exec_step(&command, cap, deadline) {
            Ok(output) => output,
            Err(failure) => return self.step_outcome(input.clone(), failure),
        };
        match output.status {
            0 => {
                let text = output.stdout.clone();
                let (text, truncated) = if text.len() > read_limit as usize {
                    let mut end = read_limit as usize;
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    (text[..end].to_string(), true)
                } else {
                    (text, false)
                };
                let mut outcome = ToolOutcome::success(input.clone(), text);
                outcome.truncated = truncated;
                if truncated {
                    outcome.warnings.push("read-output-truncated".to_string());
                }
                outcome
            }
            3 => ToolOutcome::failure(input.clone(), ToolError::NotFound, "file does not exist"),
            4 => ToolOutcome::failure(
                input.clone(),
                ToolError::NotAFile,
                "path is not a regular file",
            ),
            status => {
                self.environment_outcome(input.clone(), format!("read command exited {status}"))
            }
        }
    }

    fn write_file(&mut self, input: &Value, deadline: Instant) -> ToolOutcome {
        let path = match string_field(input, "path") {
            Ok(path) => path.to_string(),
            Err(outcome) => return outcome,
        };
        let content = match string_field(input, "content") {
            Ok(content) => content.to_string(),
            Err(outcome) => return outcome,
        };
        if let Err(code) = validate_path(&path) {
            return ToolOutcome::failure(input.clone(), code, "path is outside /workspace/repo");
        }
        let dest = match self.resolve(&path, deadline) {
            Ok(dest) => dest,
            Err(failure) => return self.step_outcome(input.clone(), failure),
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return self.budget_outcome(input.clone());
        }
        let cap = Duration::from_secs(self.config.limits.tool_timeout_seconds);
        match self.runner.write_file(
            &self.container,
            &dest,
            content.as_bytes(),
            cap.min(remaining),
        ) {
            Ok(()) => ToolOutcome::success(
                input.clone(),
                format!("wrote {} bytes to {}", content.len(), path),
            ),
            // The remaining wall clock, not the tool timeout, ended the write.
            Err(WriteFileFailure::TimedOut) => {
                let failure = if remaining <= cap {
                    StepFailure::Budget
                } else {
                    StepFailure::Stop
                };
                self.step_outcome(input.clone(), failure)
            }
            Err(WriteFileFailure::PathOutsideWorkspace(message)) => {
                ToolOutcome::failure(input.clone(), ToolError::PathOutsideWorkspace, message)
            }
            Err(WriteFileFailure::VerifyFailed { expected, actual }) => {
                let mut outcome = ToolOutcome::failure(
                    input.clone(),
                    ToolError::WriteVerifyFailed,
                    format!("write verification failed: expected {expected}, found {actual}"),
                );
                outcome
                    .warnings
                    .push("write-verify-failed: file left as written".to_string());
                outcome
            }
            Err(WriteFileFailure::Environment(message)) => {
                self.environment_outcome(input.clone(), message)
            }
        }
    }

    fn delete_file(&self, input: &Value, deadline: Instant) -> ToolOutcome {
        let path = match string_field(input, "path") {
            Ok(path) => path,
            Err(outcome) => return outcome,
        };
        if let Err(code) = validate_path(path) {
            return ToolOutcome::failure(input.clone(), code, "path is outside /workspace/repo");
        }
        let dest = match self.resolve(path, deadline) {
            Ok(dest) => dest,
            Err(failure) => return self.step_outcome(input.clone(), failure),
        };
        let cap = Duration::from_secs(self.config.limits.tool_timeout_seconds);
        let command = vec![
            "sh".to_string(),
            "-c".to_string(),
            "if [ ! -e \"$1\" ]; then exit 3; fi; if [ -f \"$1\" ]; then \
             rm -f -- \"$1\"; else exit 4; fi"
                .to_string(),
            "sh".to_string(),
            dest,
        ];
        let output = match self.exec_step(&command, cap, deadline) {
            Ok(output) => output,
            Err(failure) => return self.step_outcome(input.clone(), failure),
        };
        match output.status {
            0 => ToolOutcome::success(input.clone(), format!("deleted {path}")),
            3 => ToolOutcome::failure(input.clone(), ToolError::NotFound, "file does not exist"),
            4 => ToolOutcome::failure(
                input.clone(),
                ToolError::NotAFile,
                "path is not a regular file",
            ),
            status => {
                self.environment_outcome(input.clone(), format!("rm command exited {status}"))
            }
        }
    }

    fn run_tests(&self, input: &Value, deadline: Instant) -> ToolOutcome {
        let cap = Duration::from_secs(
            self.config
                .limits
                .tool_timeout_seconds
                .min(self.config.development_tests.timeout_seconds),
        );
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return self.budget_outcome(input.clone());
        }
        let effective = cap.min(remaining);
        let budget_limited = remaining <= cap;
        let seq = self.seq;
        let rc = format!("/tmp/{seq}.rc");
        let done = format!("/tmp/{seq}.done");
        let pgid = format!("/tmp/{seq}.pgid");
        let timeout = format!("/tmp/{seq}.timeout");
        let state = format!("/tmp/{seq}.state");
        let limit = format!("{:.3}s", effective.as_secs_f64());
        let mut command = vec![
            "sh".to_string(),
            "-c".to_string(),
            OUTER_WRAPPER.to_string(),
            "sh".to_string(),
            rc.clone(),
            done.clone(),
            pgid.clone(),
            timeout.clone(),
            state,
            limit,
            INNER_WRAPPER.to_string(),
        ];
        command.push("sh".to_string());
        command.push("-c".to_string());
        command.push("cd \"$1\" || exit 126; shift; exec \"$@\"".to_string());
        command.push("sh".to_string());
        command.push(self.config.development_tests.workdir.clone());
        command.extend(self.config.development_tests.command.iter().cloned());
        let host_timeout = effective + Duration::from_secs(5);
        let output = match self.runner.exec(&self.container, &command, host_timeout) {
            Ok(output) => output,
            Err(CommandFailure::TimedOut) => {
                let verdict = resolve_wrapper(&WrapperDecision::HostFailure, None);
                return self.verdict_outcome(input.clone(), verdict);
            }
            Err(failure) => {
                // Row 2: `docker exec` itself failed, so the group is unknown.
                // Reporting an environment failure here would skip the
                // `stop-unconfirmed` contract.
                let verdict = resolve_wrapper(&WrapperDecision::HostFailure, None);
                let mut outcome = self.verdict_outcome(input.clone(), verdict);
                outcome
                    .warnings
                    .push(format!("test wrapper exec failed: {failure:?}"));
                return outcome;
            }
        };
        let markers = if output.status == 0 {
            let markers_command = vec![
                "sh".to_string(),
                "-c".to_string(),
                MARKER_READER.to_string(),
                "sh".to_string(),
                rc,
                done,
                timeout,
                pgid.clone(),
            ];
            match self
                .runner
                .exec(&self.container, &markers_command, CLEANUP_TIMEOUT)
            {
                // A collection command that reports failure did not deliver a
                // usable arbitration, even if it printed complete-looking lines.
                Ok(exec) if exec.status == 0 => parse_markers(&exec.stdout),
                Ok(_) | Err(_) => None,
            }
        } else {
            None
        };
        let decision = classify_wrapper(output.status, markers.as_ref());
        let stopped = match &decision {
            WrapperDecision::Returned { .. } => self.probe_group(
                markers.as_ref().and_then(|state| state.pgid.as_deref()),
                CLEANUP_TIMEOUT,
            ),
            WrapperDecision::Timed { .. } => self.probe_group(
                markers.as_ref().and_then(|state| state.pgid.as_deref()),
                CLEANUP_TIMEOUT,
            ),
            _ => None,
        };
        let verdict = resolve_wrapper(&decision, stopped);
        let mut outcome = self.verdict_outcome(input.clone(), verdict);
        if outcome.ok {
            let mut text = output.stdout;
            text.push_str(&output.stderr);
            outcome.output = text;
            outcome.truncated = false;
        }
        if outcome.interrupted == Some(Interrupted::ToolTimeout) && budget_limited {
            outcome.interrupted = Some(Interrupted::BudgetTimeout);
        }
        outcome
    }

    fn verdict_outcome(&self, input: Value, verdict: WrapperVerdict) -> ToolOutcome {
        match verdict {
            WrapperVerdict::Environment(message) => {
                self.environment_outcome(input, message.to_string())
            }
            WrapperVerdict::StopUnconfirmed { contradiction } => {
                let mut outcome = self.stop_outcome(input);
                if contradiction {
                    outcome
                        .warnings
                        .push("execution markers contradicted the arbitration".to_string());
                }
                outcome
            }
            WrapperVerdict::Returned { exit_code } => {
                let mut outcome = ToolOutcome::success(input, "");
                outcome.exit_code = Some(exit_code);
                outcome
            }
            WrapperVerdict::TimedOut => {
                let mut outcome = ToolOutcome::success(input, "");
                outcome.exit_code = Some(137);
                outcome.interrupted = Some(Interrupted::ToolTimeout);
                outcome
            }
        }
    }

    fn probe_group(&self, pgid: Option<&str>, budget: Duration) -> Option<bool> {
        let pgid = pgid?;
        if pgid.parse::<u64>().ok()? == 0 {
            return None;
        }
        // The whole confirmation, including retries, must fit the cleanup
        // budget instead of restarting it on every attempt.
        let deadline = Instant::now() + budget;
        for attempt in 0..11 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let command = vec![
                "sh".to_string(),
                "-c".to_string(),
                STOP_PROBE.to_string(),
                "stop-probe".to_string(),
                pgid.to_string(),
            ];
            match self.runner.exec(&self.container, &command, remaining) {
                Ok(output) if output.status == 0 => {
                    // Only the exact probe line confirms a stopped group; a
                    // decorated line could come from anything else in the log.
                    let stdout = output.stdout.strip_suffix('\n').unwrap_or(&output.stdout);
                    if stdout == "LIVE 0" {
                        return Some(true);
                    }
                    if stdout.starts_with("LIVE ") {
                        if attempt < 10 {
                            if deadline.saturating_duration_since(Instant::now())
                                <= Duration::from_millis(100)
                            {
                                return Some(false);
                            }
                            std::thread::sleep(Duration::from_millis(100));
                            continue;
                        }
                        return Some(false);
                    }
                    return None;
                }
                Ok(output) if output.status == 5 => {
                    if attempt < 10 {
                        if deadline.saturating_duration_since(Instant::now())
                            <= Duration::from_millis(100)
                        {
                            return None;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                        continue;
                    }
                    return None;
                }
                Ok(_) => return None,
                Err(_) => return None,
            }
        }
        None
    }

    fn commit(&self, input: &Value, deadline: Instant) -> ToolOutcome {
        let message = match string_field(input, "message") {
            Ok(message) if !message.is_empty() => message.to_string(),
            Ok(_) => {
                return ToolOutcome::failure(
                    input.clone(),
                    ToolError::InvalidArguments,
                    "commit message must not be empty",
                )
            }
            Err(outcome) => return outcome,
        };
        let path = match input.get("paths").and_then(Value::as_array) {
            Some(paths) if paths.len() == 1 => match paths[0].as_str() {
                Some(path) => path.to_string(),
                None => {
                    return ToolOutcome::failure(
                        input.clone(),
                        ToolError::InvalidArguments,
                        "paths must contain one string",
                    )
                }
            },
            _ => {
                return ToolOutcome::failure(
                    input.clone(),
                    ToolError::PathNotAllowed,
                    "commit accepts exactly one literal file path",
                )
            }
        };
        if let Err(code) = validate_path(&path) {
            return ToolOutcome::failure(input.clone(), code, "path is outside /workspace/repo");
        }
        let dest = match self.resolve(&path, deadline) {
            Ok(dest) => dest,
            Err(failure) => return self.commit_step_outcome(input.clone(), failure, None),
        };
        let directory_check = vec![
            "sh".to_string(),
            "-c".to_string(),
            "if [ -d \"$1\" ]; then exit 4; fi".to_string(),
            "sh".to_string(),
            dest,
        ];
        let checked = match self.exec_step(
            &directory_check,
            Duration::from_secs(self.config.limits.tool_timeout_seconds),
            deadline,
        ) {
            Ok(output) => output,
            Err(failure) => return self.commit_step_outcome(input.clone(), failure, None),
        };
        if checked.status == 4 {
            return ToolOutcome::failure(
                input.clone(),
                ToolError::PathNotAllowed,
                "commit paths must name one regular file, not a directory",
            );
        }
        if checked.status != 0 {
            return self.environment_outcome(
                input.clone(),
                format!("directory check exited {}", checked.status),
            );
        }
        let pre_head = match self.git(&["rev-parse", "HEAD"], CLEANUP_TIMEOUT) {
            Ok(output) if output.status == 0 => output.stdout.trim().to_string(),
            Ok(_) => return self.git_failure(input.clone(), None),
            Err(failure) => return self.environment_outcome(input.clone(), format!("{failure:?}")),
        };
        if !is_sha(&pre_head) {
            return self.git_failure(input.clone(), None);
        }
        if let Err(failure) = self.git_step(&["read-tree", "HEAD"], deadline) {
            return self.commit_step_outcome(input.clone(), failure, Some(pre_head));
        }
        let add = vec![
            "git".to_string(),
            "-C".to_string(),
            REPO_ROOT.to_string(),
            "--literal-pathspecs".to_string(),
            "add".to_string(),
            "-A".to_string(),
            "--".to_string(),
            path.clone(),
        ];
        match self.exec_step(
            &add,
            Duration::from_secs(self.config.limits.tool_timeout_seconds),
            deadline,
        ) {
            Ok(output) if output.status == 0 => {}
            Ok(_) => return self.ordinary_failure(input.clone(), "git add failed"),
            Err(failure) => {
                return self.commit_step_outcome(input.clone(), failure, Some(pre_head))
            }
        }
        let diff = match self.git_step(&["diff", "--cached", "--quiet", "HEAD"], deadline) {
            Ok(output) => output,
            Err(failure) => {
                return self.commit_step_outcome(input.clone(), failure, Some(pre_head))
            }
        };
        if diff.status == 0 {
            let mut outcome = ToolOutcome::failure(
                input.clone(),
                ToolError::NothingToCommit,
                "the declared file has no staged changes",
            );
            self.rollback(&mut outcome);
            return outcome;
        }
        if diff.status != 1 {
            let mut outcome = self.ordinary_failure(input.clone(), "git diff probe failed");
            self.rollback(&mut outcome);
            return outcome;
        }
        let commit_command = vec![
            "git".to_string(),
            "-C".to_string(),
            REPO_ROOT.to_string(),
            "-c".to_string(),
            "core.hooksPath=".to_string(),
            "-c".to_string(),
            "commit.gpgsign=false".to_string(),
            "-c".to_string(),
            "user.name=rpatchtrial".to_string(),
            "-c".to_string(),
            "user.email=agent@rpatchtrial.local".to_string(),
            "commit".to_string(),
            "--no-verify".to_string(),
            "-m".to_string(),
            message,
        ];
        let commit_output = match self.exec_step(
            &commit_command,
            Duration::from_secs(self.config.limits.tool_timeout_seconds),
            deadline,
        ) {
            Ok(output) => output,
            Err(failure) => {
                return self.commit_step_outcome(input.clone(), failure, Some(pre_head))
            }
        };
        let post_head = match self.git(&["rev-parse", "HEAD"], CLEANUP_TIMEOUT) {
            Ok(output) if output.status == 0 => output.stdout.trim().to_string(),
            _ => {
                let mut outcome = ToolOutcome::failure(
                    input.clone(),
                    ToolError::CommitUnconfirmed,
                    "git commit may have moved HEAD but the new HEAD is unreadable",
                );
                outcome.interrupted = None;
                outcome.commit_pre_head = Some(pre_head);
                outcome.fatal = Some(StageError::new(
                    Stage::Internal,
                    ErrorCode::Internal,
                    "commit-unconfirmed",
                ));
                outcome
                    .warnings
                    .push("HEAD may have advanced; do not reuse this workspace".to_string());
                return outcome;
            }
        };
        if !is_sha(&post_head) || post_head == pre_head {
            let mut outcome = if commit_output.status == 0 {
                ToolOutcome::failure(
                    input.clone(),
                    ToolError::NothingToCommit,
                    "the commit did not move HEAD",
                )
            } else {
                self.ordinary_failure(
                    input.clone(),
                    format!("git commit exited {}", commit_output.status),
                )
            };
            self.rollback(&mut outcome);
            return outcome;
        }
        let mut outcome =
            ToolOutcome::success(input.clone(), format!("committed {post_head} ({path})"));
        outcome.commit_sha = Some(post_head);
        outcome.commit_pre_head = Some(pre_head);
        outcome
    }

    fn git_step(
        &self,
        args: &[&str],
        deadline: Instant,
    ) -> std::result::Result<ExecOutput, StepFailure> {
        let mut command = vec!["git".to_string(), "-C".to_string(), REPO_ROOT.to_string()];
        command.extend(args.iter().map(|arg| arg.to_string()));
        self.exec_step(
            &command,
            Duration::from_secs(self.config.limits.tool_timeout_seconds),
            deadline,
        )
    }

    fn git(
        &self,
        args: &[&str],
        timeout: Duration,
    ) -> std::result::Result<ExecOutput, CommandFailure> {
        let mut command = vec!["git".to_string(), "-C".to_string(), REPO_ROOT.to_string()];
        command.extend(args.iter().map(|arg| arg.to_string()));
        self.runner.exec(&self.container, &command, timeout)
    }

    fn rollback(&self, outcome: &mut ToolOutcome) {
        match self.git(&["read-tree", "HEAD"], CLEANUP_TIMEOUT) {
            Ok(output) if output.status == 0 => {}
            _ => outcome.warnings.push("index-rollback-failed".to_string()),
        }
    }

    fn ordinary_failure(&self, input: Value, message: impl Into<String>) -> ToolOutcome {
        ToolOutcome {
            ok: false,
            output: message.into(),
            ..ToolOutcome::success(input, "")
        }
    }

    fn git_failure(&self, input: Value, pre_head: Option<String>) -> ToolOutcome {
        let mut outcome = self.ordinary_failure(input, "git command failed");
        outcome.commit_pre_head = pre_head;
        outcome
    }

    fn commit_step_outcome(
        &self,
        input: Value,
        failure: StepFailure,
        pre_head: Option<String>,
    ) -> ToolOutcome {
        match failure {
            StepFailure::Budget => self.finalize_budget_commit(input, pre_head),
            StepFailure::Stop => self.stop_outcome(input),
            StepFailure::PathOutside(message) => {
                ToolOutcome::failure(input, ToolError::PathOutsideWorkspace, message)
            }
            StepFailure::Environment(message) => self.environment_outcome(input, message),
        }
    }

    fn finalize_budget_commit(&self, input: Value, pre_head: Option<String>) -> ToolOutcome {
        let mut outcome = self.budget_outcome(input);
        outcome.commit_pre_head = pre_head.clone();
        let rollback_failed = !matches!(
            self.git(&["read-tree", "HEAD"], CLEANUP_TIMEOUT),
            Ok(output) if output.status == 0
        );
        match self.git(&["rev-parse", "HEAD"], CLEANUP_TIMEOUT) {
            Ok(output) if output.status == 0 && is_sha(output.stdout.trim()) => {
                let post_head = output.stdout.trim();
                if pre_head.as_deref() == Some(post_head) {
                    outcome.ok = false;
                    outcome.output =
                        "the wall-clock budget stopped the commit before HEAD moved".to_string();
                } else {
                    outcome.ok = true;
                    outcome.commit_sha = Some(post_head.to_string());
                    outcome.output = format!("committed {post_head} while the budget expired");
                }
            }
            _ => {
                outcome.ok = false;
                outcome.interrupted = None;
                outcome.error_code = Some(ToolError::CommitUnconfirmed);
                outcome.fatal = Some(StageError::new(
                    Stage::Internal,
                    ErrorCode::Internal,
                    "commit-unconfirmed",
                ));
                outcome.output = "commit-unconfirmed: HEAD may have advanced".to_string();
                outcome
                    .warnings
                    .push("wall clock exhausted and HEAD may have moved".to_string());
            }
        }
        if rollback_failed {
            outcome.warnings.push("index-rollback-failed".to_string());
        }
        outcome
    }
}

impl ToolExecutor for ContainerToolExecutor<'_> {
    fn execute(&mut self, call: &ToolCall, deadline: Instant) -> ToolOutcome {
        self.seq += 1;
        let limit = self.config.limits.max_tool_output_bytes as usize;
        let Some(allowed) = allowed_arguments(&call.name) else {
            // `tools[].input` is typed as an object by the record schema even
            // when the model sent an array or a bare string.
            let outcome = ToolOutcome::failure(
                recorded_input(call),
                ToolError::UnknownTool,
                format!("unknown tool {:?}", call.name),
            );
            self.last = Some(outcome.observation());
            return finish(outcome, limit);
        };
        let input = match parse_object(call) {
            Ok(input) => input,
            Err(outcome) => {
                self.last = Some(outcome.observation());
                return finish(outcome, limit);
            }
        };
        // Every tool declares `additionalProperties:false`; an undeclared key is
        // a malformed call, not something to ignore.
        let unknown_key = input
            .as_object()
            .and_then(|object| object.keys().find(|key| !allowed.contains(&key.as_str())))
            .cloned();
        if let Some(key) = unknown_key {
            let outcome = ToolOutcome::failure(
                input,
                ToolError::InvalidArguments,
                format!("unknown argument {key:?} for {:?}", call.name),
            );
            self.last = Some(outcome.observation());
            return finish(outcome, limit);
        }
        let outcome = match call.name.as_str() {
            "read_file" => self.read_file(&input, deadline),
            "write_file" => self.write_file(&input, deadline),
            "delete_file" => self.delete_file(&input, deadline),
            "run_tests" => self.run_tests(&input, deadline),
            "commit" => self.commit(&input, deadline),
            other => ToolOutcome::failure(
                input,
                ToolError::UnknownTool,
                format!("unknown tool {other:?}"),
            ),
        };
        let outcome = finish(outcome, limit);
        self.last = Some(outcome.observation());
        outcome
    }

    fn last_observation(&self) -> Option<ToolObservation> {
        self.last.clone()
    }
}

/// Argument keys each tool declares in `model-tools.md` §3.
fn allowed_arguments(name: &str) -> Option<&'static [&'static str]> {
    match name {
        "read_file" | "delete_file" => Some(&["path"]),
        "write_file" => Some(&["path", "content"]),
        "run_tests" => Some(&[]),
        "commit" => Some(&["message", "paths"]),
        _ => None,
    }
}

/// Task metadata available to the system prompt.
pub fn task_context(task: &TaskRecord) -> String {
    format!("task {} {}", task.task_id, task.task_version)
}
