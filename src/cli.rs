//! Command-line model and exit codes.
//!
//! Mirrors `specs/001-fixed-task-grading/contracts/cli.md`.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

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
pub struct GradeArgs {
    /// Task record file.
    #[arg(long, value_name = "task.json")]
    pub task: PathBuf,
    /// Candidate patch file; blank content means baseline.
    #[arg(long, value_name = "patch-file", group = "candidate")]
    pub candidate: Option<PathBuf>,
    /// Grade the unmodified baseline.
    #[arg(long, group = "candidate")]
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
