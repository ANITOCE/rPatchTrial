//! SHA-256 digests for task files, grading materials and candidate patches.

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::{ErrorCode, Result, Stage, StageError};

/// Prefix used by every digest recorded in JSON (`sha256:<64 lowercase hex>`).
pub const DIGEST_PREFIX: &str = "sha256:";

/// Lowercase hex SHA-256 of `bytes` (64 characters, no prefix).
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `sha256:<64 lowercase hex>` digest of `bytes`.
pub fn sha256_digest(bytes: &[u8]) -> String {
    format!("{DIGEST_PREFIX}{}", sha256_hex(bytes))
}

/// Returns `true` only for `sha256:` followed by exactly 64 lowercase hex digits.
pub fn is_digest(value: &str) -> bool {
    match value.strip_prefix(DIGEST_PREFIX) {
        Some(hex) => {
            hex.len() == 64
                && hex
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        }
        None => false,
    }
}

/// Digest of a file's raw bytes.
pub fn file_digest(path: &Path) -> Result<String> {
    let bytes = fs::read(path).map_err(|error| {
        StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("cannot read {}: {error}", path.display()),
        )
    })?;
    Ok(sha256_digest(&bytes))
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
pub fn materials_digest(dir: &Path) -> Result<String> {
    let mut files = Vec::new();
    collect_files(dir, dir, &mut files)?;
    files.sort_by(|left, right| left.0.cmp(&right.0));

    let mut hasher = Sha256::new();
    for (relative, bytes) in files {
        hasher.update(relative.as_bytes());
        hasher.update([0u8]);
        hasher.update(bytes.len().to_string().as_bytes());
        hasher.update([0u8]);
        hasher.update(sha256_hex(&bytes).as_bytes());
        hasher.update([b'\n']);
    }
    let digest = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    Ok(format!("{DIGEST_PREFIX}{digest}"))
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) -> Result<()> {
    let entries = fs::read_dir(dir).map_err(|error| {
        StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("cannot read materials directory {}: {error}", dir.display()),
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            StageError::new(
                Stage::Internal,
                ErrorCode::Internal,
                format!("cannot read materials entry in {}: {error}", dir.display()),
            )
        })?;
        let path: PathBuf = entry.path();
        if path.is_dir() {
            collect_files(root, &path, out)?;
        } else {
            let relative = path
                .strip_prefix(root)
                .map_err(|error| {
                    StageError::new(
                        Stage::Internal,
                        ErrorCode::Internal,
                        format!("cannot relativize {}: {error}", path.display()),
                    )
                })?
                .components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let bytes = fs::read(&path).map_err(|error| {
                StageError::new(
                    Stage::Internal,
                    ErrorCode::Internal,
                    format!("cannot read materials file {}: {error}", path.display()),
                )
            })?;
            out.push((relative, bytes));
        }
    }
    Ok(())
}
