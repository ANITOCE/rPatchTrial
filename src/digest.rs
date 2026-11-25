//! SHA-256 digests for task files, grading materials and candidate patches.

use std::path::Path;

use crate::error::{ErrorCode, Result, Stage, StageError};

/// Prefix used by every digest recorded in JSON (`sha256:<64 lowercase hex>`).
pub const DIGEST_PREFIX: &str = "sha256:";

/// Lowercase hex SHA-256 of `bytes` (64 characters, no prefix).
pub fn sha256_hex(_bytes: &[u8]) -> String {
    String::new()
}

/// `sha256:<64 lowercase hex>` digest of `bytes`.
pub fn sha256_digest(_bytes: &[u8]) -> String {
    String::new()
}

/// Returns `true` only for `sha256:` followed by exactly 64 lowercase hex digits.
pub fn is_digest(_value: &str) -> bool {
    false
}

/// Digest of a file's raw bytes.
pub fn file_digest(_path: &Path) -> Result<String> {
    Err(StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "file digest is not implemented",
    ))
}

/// Digest of a grading materials directory.
///
/// Formula (research.md R8):
/// `sha256("<relpath>\0<size>\0<fileSha256>\n" for every file, sorted by relpath)`.
///
/// - `relpath` is relative to `dir` and always uses `/` separators.
/// - `size` is the byte length in decimal.
/// - `fileSha256` is lowercase hex without the `sha256:` prefix.
/// - Directories contribute no entries.
///
/// The returned value carries the `sha256:` prefix.
pub fn materials_digest(_dir: &Path) -> Result<String> {
    Err(StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "materials digest is not implemented",
    ))
}
