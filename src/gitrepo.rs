//! Baseline reachability checks and `git bundle` transport.
//!
//! Host-side flow (research.md R6/R15):
//! 1. `verify_baseline` — the commit resolves and is reachable from a ref.
//! 2. `create_bundle` — `git bundle create <dest> --all`.
//! 3. `verify_bundle_clone` — clone the bundle, `git cat-file -e <sha>^{commit}`,
//!    `git checkout --detach <sha>`, then `git rev-parse HEAD` must equal the
//!    fixed commit. Used on the host before inputs are copied into a container.

use std::path::Path;

use crate::error::{ErrorCode, Result, Stage, StageError};

/// Returns `true` when `commit` names a commit object in `repo`.
///
/// Uses `git cat-file -e <commit>^{commit}`; an unknown commit is `Ok(false)`,
/// not an error. A missing repository is `internal` / `internal`.
pub fn commit_exists(_repo: &Path, _commit: &str) -> Result<bool> {
    Ok(false)
}

/// Returns `true` when at least one ref contains `commit`.
///
/// Uses `git for-each-ref --contains <commit>`. Objects that still exist after
/// their branch was deleted are unreachable and must return `Ok(false)`.
pub fn commit_reachable(_repo: &Path, _commit: &str) -> Result<bool> {
    Ok(false)
}

/// Pre-flight baseline check before any container work.
///
/// - Unknown object → `task-input` / `baseline-missing`
/// - Object exists but no ref contains it → `task-input` / `baseline-unreachable`
pub fn verify_baseline(_repo: &Path, _commit: &str) -> Result<()> {
    Err(StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "baseline verification is not implemented",
    ))
}

/// Writes `git bundle create <dest> --all` for `repo`.
pub fn create_bundle(_repo: &Path, _dest: &Path) -> Result<()> {
    Err(StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "bundle creation is not implemented",
    ))
}

/// Clones `bundle` into `workdir` (which must not exist), checks out `commit`
/// detached and verifies `HEAD`.
///
/// Returns the resolved `HEAD` SHA on success.
///
/// - Commit absent from the bundle → `task-input` / `baseline-missing`
/// - Checkout or `HEAD` mismatch → `environment` / `baseline-checkout-mismatch`
/// - Other git failures → `internal` / `internal`
pub fn verify_bundle_clone(_bundle: &Path, _workdir: &Path, _commit: &str) -> Result<String> {
    Err(StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "bundle clone verification is not implemented",
    ))
}
