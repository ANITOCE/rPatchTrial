//! Command-line model and exit codes.
//!
//! Mirrors `specs/001-fixed-task-grading/contracts/cli.md`.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::docker::ContainerRunner;
use crate::record::{GradeRecord, Outcome};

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
    /// Grade a candidate patch against a fixed task.
    Grade(GradeArgs),
    /// Regrade a saved record with operator-provided expectations.
    Regrade(RegradeArgs),
    /// Task utilities.
    Task(TaskArgs),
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

impl CommandOutput {
    fn empty(exit_code: i32) -> Self {
        Self {
            exit_code,
            stdout: String::new(),
            stderr: String::new(),
        }
    }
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
        Command::Grade(args) => run_grade(&args, runner),
        Command::Regrade(args) => run_regrade(&args, runner),
        Command::Task(args) => run_task(&args, runner),
    }
}

fn run_grade(_args: &GradeArgs, _runner: &dyn ContainerRunner) -> CommandOutput {
    CommandOutput::empty(EXIT_ERROR)
}

fn run_regrade(_args: &RegradeArgs, _runner: &dyn ContainerRunner) -> CommandOutput {
    CommandOutput::empty(EXIT_ERROR)
}

fn run_task(_args: &TaskArgs, _runner: &dyn ContainerRunner) -> CommandOutput {
    CommandOutput::empty(EXIT_ERROR)
}
