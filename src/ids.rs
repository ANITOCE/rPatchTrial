//! Record identifiers and RFC 3339 UTC timestamps.
//!
//! `createdAt` / `timing.startedAt` / `timing.finishedAt` use second-precision
//! RFC 3339 UTC (`2026-11-25T01:02:03Z`). Record directory names follow
//! `specs/001-fixed-task-grading/quickstart.md`:
//! `<YYYYMMDDTHHMMSSZ>-<taskId>-<6 hex>`.

use std::time::SystemTime;

use crate::error::{ErrorCode, Result, Stage, StageError};

/// Formats an instant as second-precision RFC 3339 UTC.
///
/// `UNIX_EPOCH` formats as `1970-01-01T00:00:00Z`; sub-second precision is
/// truncated. Instants before the Unix epoch must be rejected by the caller.
pub fn format_utc(_time: SystemTime) -> String {
    String::new()
}

/// Parses a second-precision RFC 3339 UTC timestamp.
///
/// Rejected forms include offsets (`+00:00`), fractional seconds
/// (`...56.123Z`), missing `Z`, and invalid calendar dates such as
/// `2024-02-30T00:00:00Z`.
pub fn parse_rfc3339_utc(_value: &str) -> Option<SystemTime> {
    None
}

/// Returns `true` when `value` is a second-precision RFC 3339 UTC timestamp.
pub fn is_rfc3339_utc(value: &str) -> bool {
    parse_rfc3339_utc(value).is_some()
}

/// Compact UTC timestamp used inside record identifiers: `YYYYMMDDTHHMMSSZ`.
pub fn format_record_timestamp(_time: SystemTime) -> String {
    String::new()
}

/// Components parsed out of a record identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordIdParts {
    /// Compact UTC timestamp, e.g. `20261125T010203Z`.
    pub timestamp: String,
    /// Task identifier, e.g. `shipping-threshold`.
    pub task_id: String,
    /// Six lowercase hexadecimal characters.
    pub suffix: String,
}

/// Builds `<timestamp>-<taskId>-<6 hex>` from a fixed instant and suffix.
///
/// The suffix is the three supplied bytes rendered as lowercase hex, which
/// keeps tests deterministic. `task_id` must be non-empty and usable as a
/// directory-name fragment (no path separators).
pub fn format_record_id(_time: SystemTime, _task_id: &str, _suffix: [u8; 3]) -> Result<String> {
    Err(StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "record id formatting is not implemented",
    ))
}

/// Builds a record identifier for the current instant with fresh entropy.
pub fn new_record_id(_task_id: &str) -> Result<String> {
    Err(StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "record id generation is not implemented",
    ))
}

/// Parses `<YYYYMMDDTHHMMSSZ>-<taskId>-<6 lowercase hex>`.
///
/// Returns `None` for malformed timestamps, missing separators, empty task
/// identifiers and suffixes that are not exactly six lowercase hex digits.
pub fn parse_record_id(_value: &str) -> Option<RecordIdParts> {
    None
}
