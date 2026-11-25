//! Independent grading CLI for fixed coding tasks.
//!
//! Integration tests exercise the public modules directly; `main.rs` only
//! wires the command line.

pub mod cli;
pub mod digest;
pub mod docker;
pub mod error;
pub mod gitrepo;
pub mod grading;
pub mod ids;
pub mod patch;
pub mod record;
pub mod task;

pub use error::{ErrorCode, Stage, StageError};

/// Crate version, reported by the CLI.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
