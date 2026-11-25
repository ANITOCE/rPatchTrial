//! Unified-diff path parsing and `allowedPaths` scope checking.

use crate::error::{ErrorCode, Result, Stage, StageError};

/// Returns `true` when `bytes` is empty or contains only ASCII/Unicode
/// whitespace. Such a candidate is graded exactly like `--baseline`.
pub fn is_blank_patch(_bytes: &[u8]) -> bool {
    true
}

/// Returns `true` when `path` is covered by `allowed`.
///
/// A path is covered when it equals an allowed entry or starts with
/// `<entry>/` (directory prefix at a path-segment boundary). Comparison uses
/// `/` separators; backslashes are normalized to `/` first.
pub fn path_allowed(_path: &str, _allowed: &[String]) -> bool {
    false
}

/// Extracts the repository-relative paths touched by a unified diff.
///
/// - Recognizes `diff --git a/x b/y`, `--- a/x` / `+++ b/y`, `rename from` /
///   `rename to`, and `new file mode` / `deleted file mode` hunks.
/// - Strips the `a/` and `b/` prefixes and maps `/dev/null` to no path.
/// - Returns each path once, in first-seen order.
pub fn parse_patch_paths(_bytes: &[u8]) -> Result<Vec<String>> {
    Err(StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "patch path parsing is not implemented",
    ))
}

/// Rejects paths outside `allowed`.
///
/// Failure is `patch-scope` / `path-not-allowed` and names the first
/// offending path in the message.
pub fn validate_scope(_paths: &[String], _allowed: &[String]) -> Result<()> {
    Ok(())
}

/// Parses `patch` and validates its paths against `allowed`.
pub fn check_patch_scope(_patch: &[u8], _allowed: &[String]) -> Result<()> {
    Ok(())
}
