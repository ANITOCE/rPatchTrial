//! Command-line model and exit codes.
//!
//! Mirrors `specs/001-fixed-task-grading/contracts/cli.md`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use clap::{Args, Parser, Subcommand};

use crate::docker::{ContainerRunner, ImageInspect};
use crate::error::{ErrorCode, Result, Stage, StageError};
use crate::gitrepo;
use crate::grading::{
    grade, image_carries_digest, regrade, CandidateInput, GradeOutcome, GradeRequest,
    RegradeRequest,
};
use crate::record::{GradeRecord, Outcome};
use crate::run::{RunOutcome, RunRequest};
use crate::task::{self, TaskRecord};

/// Candidate passed and all checks passed.
pub const EXIT_PASSED: i32 = 0;
/// Candidate failed (`patch-scope`, `patch-apply` or a failing check).
pub const EXIT_FAILED: i32 = 1;
/// Phase error; no candidate verdict.
pub const EXIT_ERROR: i32 = 2;
/// Command-line usage error.
pub const EXIT_USAGE: i32 = 64;
/// Fatal error such as an unwritable records directory.
pub const EXIT_FATAL: i32 = 70;

/// Default records root.
pub const DEFAULT_RECORDS_DIR: &str = "runs";

#[derive(Debug, Parser)]
#[command(
    name = "rpatchtrial",
    version,
    about = "Independent grading for fixed coding tasks"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run one agent session against a fixed task.
    Run(RunArgs),
    /// Grade a candidate patch against a fixed task.
    Grade(GradeArgs),
    /// Regrade a saved record with operator-provided expectations.
    Regrade(RegradeArgs),
    /// Task utilities.
    Task(TaskArgs),
}

#[derive(Debug, Args)]
pub struct RunArgs {
    /// Task record file.
    #[arg(long, value_name = "task.json")]
    pub task: PathBuf,
    /// Run configuration file.
    #[arg(long, value_name = "run-config.json")]
    pub config: PathBuf,
    /// Records root directory.
    #[arg(long = "records-dir", value_name = "dir", default_value = DEFAULT_RECORDS_DIR)]
    pub records_dir: PathBuf,
    /// Deterministic model script instead of the real service.
    #[arg(long = "model-script", value_name = "script.json")]
    pub model_script: Option<PathBuf>,
    /// Print the run record as JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
#[command(group(
    clap::ArgGroup::new("candidate-source")
        .required(true)
        .multiple(false)
        .args(["candidate", "baseline"])
))]
pub struct GradeArgs {
    /// Task record file.
    #[arg(long, value_name = "task.json")]
    pub task: PathBuf,
    /// Candidate patch file; blank content means baseline.
    #[arg(long, value_name = "patch-file")]
    pub candidate: Option<PathBuf>,
    /// Grade the unmodified baseline.
    #[arg(long)]
    pub baseline: bool,
    /// Records root directory.
    #[arg(long = "records-dir", value_name = "dir", default_value = DEFAULT_RECORDS_DIR)]
    pub records_dir: PathBuf,
    /// Override the task grading timeout in seconds.
    #[arg(long, value_name = "seconds")]
    pub timeout: Option<u64>,
    /// Print the record as JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct RegradeArgs {
    /// Canonical record directory `<records-dir>/<recordId>`.
    #[arg(long, value_name = "record-dir")]
    pub record: PathBuf,
    /// Expected baseline commit.
    #[arg(long = "expect-baseline", value_name = "sha")]
    pub expect_baseline: String,
    /// Expected image digest.
    #[arg(long = "expect-image", value_name = "sha256")]
    pub expect_image: String,
    /// Expected grading materials digest.
    #[arg(long = "expect-tests", value_name = "sha256")]
    pub expect_tests: String,
    /// Records root directory for the new record.
    #[arg(long = "records-dir", value_name = "dir", default_value = DEFAULT_RECORDS_DIR)]
    pub records_dir: PathBuf,
    /// Override the task grading timeout in seconds.
    #[arg(long, value_name = "seconds")]
    pub timeout: Option<u64>,
    /// Print the new record as JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct TaskArgs {
    #[command(subcommand)]
    pub command: TaskCommand,
}

#[derive(Debug, Subcommand)]
pub enum TaskCommand {
    /// Validate a task record without creating a container.
    Validate(ValidateArgs),
}

#[derive(Debug, Args)]
pub struct ValidateArgs {
    /// Task record file.
    #[arg(long, value_name = "task.json")]
    pub task: PathBuf,
    /// Print the validation result as JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

/// Exit code for a finished record.
pub fn exit_code_for(record: &GradeRecord) -> i32 {
    match record.outcome {
        Outcome::Passed => EXIT_PASSED,
        Outcome::Failed => EXIT_FAILED,
        Outcome::Error => EXIT_ERROR,
    }
}

/// Text a command writes to stdout/stderr plus the process exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Parses `args` and runs the selected command against `runner`.
///
/// Help/version requests exit `0`; every other parser complaint exits `64`
/// (`EXIT_USAGE`). The binary only has to forward the returned streams and
/// exit code.
pub fn run_args<I, T>(args: I, runner: &dyn ContainerRunner) -> CommandOutput
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error) => {
            return match error.kind() {
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => {
                    CommandOutput {
                        exit_code: EXIT_PASSED,
                        stdout: error.to_string(),
                        stderr: String::new(),
                    }
                }
                _ => CommandOutput {
                    exit_code: EXIT_USAGE,
                    stdout: String::new(),
                    stderr: error.to_string(),
                },
            };
        }
    };
    match cli.command {
        Command::Run(args) => run_run(&args, runner),
        Command::Grade(args) => run_grade(&args, runner),
        Command::Regrade(args) => run_regrade(&args, runner),
        Command::Task(args) => run_task(&args, runner),
    }
}

fn run_run(args: &RunArgs, runner: &dyn ContainerRunner) -> CommandOutput {
    if args.task.as_os_str().is_empty() {
        return usage("--task must not be empty");
    }
    if args.config.as_os_str().is_empty() {
        return usage("--config must not be empty");
    }
    if args.records_dir.as_os_str().is_empty() {
        return usage("--records-dir must not be empty");
    }
    let request = RunRequest {
        task_file: args.task.clone(),
        config_file: args.config.clone(),
        records_dir: args.records_dir.clone(),
        model_script: args.model_script.clone(),
    };
    match crate::run::run(&request, runner) {
        Ok(outcome) => finished_run(outcome, args.json),
        Err(error) if error.stage == Stage::AgentInput => usage(error.message),
        Err(error) => CommandOutput {
            exit_code: EXIT_FATAL,
            stdout: String::new(),
            stderr: format!("error: cannot complete the run: {}\n", error.message),
        },
    }
}

fn finished_run(outcome: RunOutcome, json: bool) -> CommandOutput {
    let mut stderr = String::new();
    for warning in &outcome.record.warnings {
        stderr.push_str(&format!("warning: {warning}\n"));
    }
    let stdout = if json {
        match outcome.record.to_json_pretty() {
            Ok(json) => json,
            Err(error) => {
                stderr.push_str(&format!("error: {}\n", error.message));
                return CommandOutput {
                    exit_code: EXIT_FATAL,
                    stdout: String::new(),
                    stderr,
                };
            }
        }
    } else {
        crate::run::render_summary(&outcome)
    };
    CommandOutput {
        exit_code: outcome.exit_code,
        stdout,
        stderr,
    }
}

fn run_grade(args: &GradeArgs, runner: &dyn ContainerRunner) -> CommandOutput {
    if args.task.as_os_str().is_empty() {
        return usage("--task must not be empty");
    }
    if args.records_dir.as_os_str().is_empty() {
        return usage("--records-dir must not be empty");
    }
    if args.timeout == Some(0) {
        return usage("--timeout must be a positive number of seconds");
    }
    if let Some(candidate) = &args.candidate {
        if candidate.as_os_str().is_empty() {
            return usage("--candidate must not be empty");
        }
    }
    let candidate = match (&args.candidate, args.baseline) {
        (_, true) => CandidateInput::Baseline,
        (Some(path), false) => CandidateInput::Patch(path.clone()),
        (None, false) => return usage("one of --candidate or --baseline is required"),
    };
    let request = GradeRequest {
        task_file: args.task.clone(),
        candidate,
        records_dir: args.records_dir.clone(),
        timeout_seconds: args.timeout,
    };

    match grade(&request, runner) {
        Ok(outcome) => finished(outcome, args.json),
        Err(error) => {
            let mut stderr = String::new();
            fatal(&error, &mut stderr)
        }
    }
}

fn run_regrade(args: &RegradeArgs, runner: &dyn ContainerRunner) -> CommandOutput {
    if args.record.as_os_str().is_empty() {
        return usage("--record must not be empty");
    }
    if args.records_dir.as_os_str().is_empty() {
        return usage("--records-dir must not be empty");
    }
    if args.timeout == Some(0) {
        return usage("--timeout must be a positive number of seconds");
    }
    if args.expect_baseline.is_empty()
        || args.expect_image.is_empty()
        || args.expect_tests.is_empty()
    {
        return usage("--expect-baseline, --expect-image and --expect-tests must not be empty");
    }
    let request = RegradeRequest {
        record_dir: args.record.clone(),
        expect_baseline: args.expect_baseline.clone(),
        expect_image: args.expect_image.clone(),
        expect_tests: args.expect_tests.clone(),
        records_dir: args.records_dir.clone(),
        timeout_seconds: args.timeout,
    };
    match regrade(&request, runner) {
        Ok(outcome) => finished(outcome, args.json),
        Err(error) => {
            let mut stderr = String::new();
            fatal(&error, &mut stderr)
        }
    }
}

fn finished(outcome: GradeOutcome, json: bool) -> CommandOutput {
    let mut stderr = warnings(&outcome.record);
    let stdout = if json {
        match outcome.record.to_json_pretty() {
            Ok(json) => json,
            Err(error) => return fatal(&error, &mut stderr),
        }
    } else {
        render_summary(&outcome.record, &outcome.record_dir)
    };
    CommandOutput {
        exit_code: outcome.exit_code,
        stdout,
        stderr,
    }
}

fn run_task(args: &TaskArgs, runner: &dyn ContainerRunner) -> CommandOutput {
    match &args.command {
        TaskCommand::Validate(validate) => run_validate(validate, runner),
    }
}

fn run_validate(args: &ValidateArgs, runner: &dyn ContainerRunner) -> CommandOutput {
    if args.task.as_os_str().is_empty() {
        return usage("--task must not be empty");
    }
    match validate_task(&args.task, runner) {
        Ok((task, image)) => {
            if args.json {
                let value = serde_json::json!({
                    "valid": true,
                    "taskId": task.task_id,
                    "taskVersion": task.task_version,
                    "baselineCommit": task.baseline.commit,
                    "image": {
                        "reference": task.image.reference,
                        "digest": task.image.digest,
                        "platform": task.image.platform,
                    },
                    "testsDigest": task.grading.tests_digest,
                    "expectedChecks": task
                        .expected_checks
                        .iter()
                        .map(|check| check.id.as_str())
                        .collect::<Vec<_>>(),
                });
                match pretty_json(&value) {
                    Ok(stdout) => CommandOutput {
                        exit_code: EXIT_PASSED,
                        stdout,
                        stderr: String::new(),
                    },
                    Err(error) => {
                        let mut stderr = String::new();
                        fatal(&error, &mut stderr)
                    }
                }
            } else {
                let checks = task
                    .expected_checks
                    .iter()
                    .map(|check| check.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                CommandOutput {
                    exit_code: EXIT_PASSED,
                    stdout: format!(
                        "valid: {} {}\nbaseline: {}\nimage: {} ({}, {})\ntests: {}\nchecks: {}\n",
                        task.task_id,
                        task.task_version,
                        task.baseline.commit,
                        reference_with_digest(&task.image.reference, &task.image.digest),
                        image.platform,
                        image.id,
                        task.grading.tests_digest,
                        checks
                    ),
                    stderr: String::new(),
                }
            }
        }
        Err(error) => {
            if args.json {
                let value = serde_json::json!({
                    "valid": false,
                    "stage": error.stage.as_str(),
                    "code": error.code.map(|code| code.as_str()),
                    "error": error.message,
                });
                match pretty_json(&value) {
                    Ok(stdout) => CommandOutput {
                        exit_code: EXIT_ERROR,
                        stdout,
                        stderr: String::new(),
                    },
                    Err(serialize_error) => {
                        let mut stderr = String::new();
                        fatal(&serialize_error, &mut stderr)
                    }
                }
            } else {
                CommandOutput {
                    exit_code: EXIT_ERROR,
                    stdout: format!(
                        "stage: {}\ncode: {}\nerror: {}\n",
                        error.stage,
                        error
                            .code
                            .map(|code| code.as_str().to_string())
                            .unwrap_or_else(|| "(none)".to_string()),
                        error.message
                    ),
                    stderr: String::new(),
                }
            }
        }
    }
}

fn validate_task(
    task_file: &Path,
    runner: &dyn ContainerRunner,
) -> Result<(TaskRecord, ImageInspect)> {
    let loaded = task::load_task(task_file)?;
    loaded.task.verify_anchors(task_file)?;
    let paths = loaded.task.verify_files(task_file)?;
    gitrepo::verify_baseline(&paths.repository, &loaded.task.baseline.commit)?;
    let image = runner
        .inspect_image(&loaded.task.image.reference)
        .map_err(|failure| {
            StageError::new(
                Stage::TaskInput,
                ErrorCode::ImageMissing,
                format!(
                    "local image {} is unavailable: {failure:?}",
                    loaded.task.image.reference
                ),
            )
        })?;
    if !image_carries_digest(&image, &loaded.task.image.digest) {
        return Err(StageError::new(
            Stage::TaskInput,
            ErrorCode::ImageMissing,
            format!(
                "local image {} does not carry {}",
                loaded.task.image.reference, loaded.task.image.digest
            ),
        ));
    }
    if image.platform != loaded.task.image.platform {
        return Err(StageError::new(
            Stage::TaskInput,
            ErrorCode::ImagePlatformMismatch,
            format!(
                "local image platform {} does not match {}",
                image.platform, loaded.task.image.platform
            ),
        ));
    }
    Ok((loaded.task, image))
}

fn usage(message: impl Into<String>) -> CommandOutput {
    CommandOutput {
        exit_code: EXIT_USAGE,
        stdout: String::new(),
        stderr: format!("error: {}\n", message.into()),
    }
}

fn fatal(error: &StageError, stderr: &mut String) -> CommandOutput {
    let exit_code = if error.code == Some(ErrorCode::RecordLockConflict) {
        EXIT_ERROR
    } else {
        EXIT_FATAL
    };
    let code = error
        .code
        .map(|code| code.as_str().to_string())
        .unwrap_or_else(|| "(none)".to_string());
    stderr.push_str(&format!(
        "error: cannot write a grading record ({} {code}): {}\n",
        error.stage, error.message
    ));
    CommandOutput {
        exit_code,
        stdout: String::new(),
        stderr: std::mem::take(stderr),
    }
}

fn warnings(record: &GradeRecord) -> String {
    let mut stderr = String::new();
    for warning in &record.warnings {
        stderr.push_str(&format!("warning: {warning}\n"));
    }
    stderr
}

fn pretty_json(value: &serde_json::Value) -> Result<String> {
    let mut json = serde_json::to_string_pretty(value).map_err(|error| {
        StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("cannot serialize command output: {error}"),
        )
    })?;
    json.push('\n');
    Ok(json)
}

fn reference_with_digest(reference: &str, digest: &str) -> String {
    if reference.contains('@') {
        reference.to_string()
    } else {
        format!("{reference}@{digest}")
    }
}

fn render_summary(record: &GradeRecord, record_dir: &Path) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    let _ = writeln!(out, "record: {}", record_dir.display());
    if let Some(parent) = &record.parent_record_id {
        let _ = writeln!(out, "parent: {parent}");
    }
    match &record.task {
        Some(task) => {
            let _ = writeln!(out, "task: {} {}", task.task_id, task.task_version);
            let _ = writeln!(
                out,
                "baseline: {} (checked out {})",
                task.baseline_commit,
                record.environment.baseline_sha.as_deref().unwrap_or("none")
            );
            let _ = writeln!(
                out,
                "image: {} ({}, {})",
                reference_with_digest(&task.image_reference, &task.image_digest),
                record
                    .environment
                    .image_platform
                    .as_deref()
                    .unwrap_or("unknown"),
                record.environment.image_id.as_deref().unwrap_or("unknown")
            );
        }
        None => {
            let _ = writeln!(out, "task: unknown");
            let _ = writeln!(out, "baseline: unknown");
            let _ = writeln!(out, "image: unknown");
        }
    }
    let _ = writeln!(
        out,
        "container: {}",
        record
            .environment
            .container_id
            .as_deref()
            .unwrap_or("(none)")
    );
    match &record.candidate {
        Some(candidate) => match candidate.kind {
            crate::record::CandidateKind::Baseline => {
                let _ = writeln!(out, "candidate: baseline");
            }
            crate::record::CandidateKind::Patch => {
                let _ = writeln!(
                    out,
                    "candidate: patch {} {}",
                    candidate.file_name.as_deref().unwrap_or("(unnamed)"),
                    candidate.sha256.as_deref().unwrap_or("(no digest)")
                );
            }
        },
        None => {
            let _ = writeln!(out, "candidate: (none)");
        }
    }
    if record.checks.is_empty() {
        let _ = writeln!(out, "checks: (none)");
    } else {
        let _ = writeln!(out, "checks:");
        for check in &record.checks {
            let status = match (check.executed, check.status) {
                (true, Some(crate::record::CheckStatus::Pass)) => "pass",
                (true, Some(crate::record::CheckStatus::Fail)) => "fail",
                _ => "not-run",
            };
            let _ = writeln!(out, "  {:<18} {status}", check.id);
        }
    }
    let _ = writeln!(
        out,
        "outcome: {}",
        match record.outcome {
            Outcome::Passed => "passed",
            Outcome::Failed => "failed",
            Outcome::Error => "error",
        }
    );
    if let Some(stage) = record.stage {
        let _ = writeln!(out, "stage: {stage}");
    }
    if let Some(error) = &record.error {
        if let Some(code) = error.code {
            let _ = writeln!(out, "code: {code}");
        }
        let _ = writeln!(out, "error: {}", error.message);
    }
    out
}
