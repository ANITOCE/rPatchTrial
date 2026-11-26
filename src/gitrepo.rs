//! Baseline reachability checks and `git bundle` transport.
//!
//! Host-side flow (research.md R6/R15):
//! 1. `verify_baseline` — the commit resolves and is reachable from a ref.
//! 2. `create_bundle` — `git bundle create <dest> --all`.
//! 3. `verify_bundle_clone` — clone the bundle, `git cat-file -e <sha>^{commit}`,
//!    `git checkout --detach <sha>`, then `git rev-parse HEAD` must equal the
//!    fixed commit. Used on the host before inputs are copied into a container.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use crate::error::{ErrorCode, Result, Stage, StageError};

/// Returns `true` when `commit` names a commit object in `repo`.
///
/// Uses `git cat-file -e <commit>^{commit}`; an unknown commit is `Ok(false)`,
/// not an error. A missing repository is `internal` / `internal`.
pub fn commit_exists(repo: &Path, commit: &str) -> Result<bool> {
    ensure_repository(repo)?;
    let output = git(repo, &["cat-file", "-e", &format!("{commit}^{{commit}}")])?;
    Ok(output.status.success())
}

/// Returns `true` when at least one ref contains `commit`.
///
/// Uses `git for-each-ref --contains <commit>`. Objects that still exist after
/// their branch was deleted are unreachable and must return `Ok(false)`.
pub fn commit_reachable(repo: &Path, commit: &str) -> Result<bool> {
    ensure_repository(repo)?;
    let output = git(repo, &["for-each-ref", "--contains", commit])?;
    Ok(output.status.success() && !output.stdout.is_empty())
}

/// Pre-flight baseline check before any container work.
///
/// - Repository missing or not a local Git repository root → `task-input` / `anchor-invalid`
/// - Unknown object → `task-input` / `baseline-missing`
/// - Object exists but no ref contains it → `task-input` / `baseline-unreachable`
pub fn verify_baseline(repo: &Path, commit: &str) -> Result<()> {
    verify_repository(repo)?;
    if !commit_exists(repo, commit)? {
        return Err(StageError::new(
            Stage::TaskInput,
            ErrorCode::BaselineMissing,
            format!(
                "baseline commit {commit} does not exist in {}",
                repo.display()
            ),
        ));
    }
    if !commit_reachable(repo, commit)? {
        return Err(StageError::new(
            Stage::TaskInput,
            ErrorCode::BaselineUnreachable,
            format!(
                "baseline commit {commit} is not reachable from any ref in {}",
                repo.display()
            ),
        ));
    }
    Ok(())
}

/// Verifies `repo` is an existing local Git repository.
///
/// A bare repository and the root of a work tree both qualify, matching the
/// approved data model ("本地 Git 仓库路径"). A missing directory, a plain
/// directory or a subdirectory of a repository fails with `task-input` /
/// `anchor-invalid`; the commit checks keep their own codes once the
/// repository exists.
pub fn verify_repository(repo: &Path) -> Result<()> {
    if !repo.is_dir() {
        return Err(anchor_invalid(format!(
            "baseline repository {} is not an existing directory",
            repo.display()
        )));
    }
    let git_dir = git(repo, &["rev-parse", "--git-dir"])?;
    if !git_dir.status.success() {
        return Err(anchor_invalid(format!(
            "baseline repository {} is not a Git repository: {}",
            repo.display(),
            String::from_utf8_lossy(&git_dir.stderr).trim()
        )));
    }
    let bare = git(repo, &["rev-parse", "--is-bare-repository"])?;
    if bare.status.success() && String::from_utf8_lossy(&bare.stdout).trim() == "true" {
        return Ok(());
    }
    let output = git(repo, &["rev-parse", "--show-toplevel"])?;
    if !output.status.success() {
        return Err(anchor_invalid(format!(
            "baseline repository {} is not a Git work tree root or bare repository: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let reported = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let same_root = match (fs::canonicalize(repo), fs::canonicalize(&reported)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    };
    if !same_root {
        return Err(anchor_invalid(format!(
            "baseline repository {} is not the root of a Git work tree or a bare repository",
            repo.display()
        )));
    }
    Ok(())
}

fn anchor_invalid(message: impl Into<String>) -> StageError {
    StageError::new(Stage::TaskInput, ErrorCode::AnchorInvalid, message)
}

/// Writes `git bundle create <dest> --all` for `repo`.
pub fn create_bundle(repo: &Path, dest: &Path) -> Result<()> {
    ensure_repository(repo)?;
    let dest = absolute_path(dest)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            StageError::new(
                Stage::Internal,
                ErrorCode::Internal,
                format!("cannot create {}: {error}", parent.display()),
            )
        })?;
    }
    let dest_text = dest.to_string_lossy().into_owned();
    let output = git(repo, &["bundle", "create", &dest_text, "--all"])?;
    if !output.status.success() {
        return Err(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!(
                "git bundle creation failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    Ok(())
}

/// Clones `bundle` into `workdir` (which must not exist), checks out `commit`
/// detached and verifies `HEAD`.
///
/// Returns the resolved `HEAD` SHA on success.
///
/// - Commit absent from the bundle → `task-input` / `baseline-unreachable`
///   (research.md R2: `--all` only carries reachable commits, so an object
///   that exists in the source repository but has no ref never arrives)
/// - Checkout or `HEAD` mismatch → `environment` / `baseline-checkout-mismatch`
/// - Other git failures → `internal` / `internal`
pub fn verify_bundle_clone(bundle: &Path, workdir: &Path, commit: &str) -> Result<String> {
    let bundle = absolute_path(bundle)?;
    let workdir = absolute_path(workdir)?;
    if workdir.exists() {
        return Err(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("clone target {} already exists", workdir.display()),
        ));
    }
    if !bundle.is_file() {
        return Err(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("bundle {} is missing", bundle.display()),
        ));
    }

    let bundle_text = bundle.to_string_lossy().into_owned();
    let workdir_text = workdir.to_string_lossy().into_owned();
    let clone = run(
        Path::new("."),
        &["clone", "-q", &bundle_text, &workdir_text],
    )?;
    if !clone.status.success() {
        return Err(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!(
                "git clone of the baseline bundle failed: {}",
                String::from_utf8_lossy(&clone.stderr).trim()
            ),
        ));
    }

    let exists = git(
        &workdir,
        &["cat-file", "-e", &format!("{commit}^{{commit}}")],
    )?;
    if !exists.status.success() {
        return Err(StageError::new(
            Stage::TaskInput,
            ErrorCode::BaselineUnreachable,
            format!("baseline commit {commit} is not carried by the bundle"),
        ));
    }

    let checkout = git(&workdir, &["checkout", "--detach", commit])?;
    if !checkout.status.success() {
        return Err(StageError::new(
            Stage::Environment,
            ErrorCode::BaselineCheckoutMismatch,
            format!(
                "git checkout --detach {commit} failed: {}",
                String::from_utf8_lossy(&checkout.stderr).trim()
            ),
        ));
    }
    let head = git(&workdir, &["rev-parse", "HEAD"])?;
    let resolved = String::from_utf8_lossy(&head.stdout).trim().to_string();
    if !head.status.success() || !resolved.eq_ignore_ascii_case(commit) {
        return Err(StageError::new(
            Stage::Environment,
            ErrorCode::BaselineCheckoutMismatch,
            format!("checked out HEAD {resolved:?} does not equal baseline {commit}"),
        ));
    }
    Ok(resolved)
}

fn git(repo: &Path, args: &[&str]) -> Result<Output> {
    run(repo, args)
}

/// Applies `patch` to the work tree at `workdir` (`git apply` without index).
///
/// `Ok(false)` means Git refused the patch; the caller leaves that verdict to
/// the container so the record stays `patch-apply`. Only a Git invocation that
/// cannot run or report is an error (`internal`).
pub fn apply_patch(workdir: &Path, patch: &Path) -> Result<bool> {
    let patch_text = patch.to_string_lossy();
    let output = git(workdir, &["apply", "--whitespace=nowarn", &patch_text])?;
    Ok(output.status.success())
}

/// Changed, untracked and ignored paths after a host patch application.
///
/// Runs `git status --porcelain=v1 -z --untracked-files=all --ignored=matching`
/// and returns the raw NUL-separated output for the scope parser in
/// [`crate::grading`].
pub fn status_paths(workdir: &Path) -> Result<String> {
    let output = git(
        workdir,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignored=matching",
        ],
    )?;
    if !output.status.success() {
        return Err(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!(
                "git status failed in {}: {}",
                workdir.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn run(dir: &Path, args: &[&str]) -> Result<Output> {
    Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "advice.detachedHead=false",
            "-c",
            "core.autocrlf=false",
            // The baseline path is always an explicit repository chosen by the
            // task, so a bare repository there is intentional. Git 2.42+
            // otherwise refuses to open one (`safe.bareRepository=explicit`).
            "-c",
            "safe.bareRepository=all",
        ])
        .args(args)
        .output()
        .map_err(|error| {
            StageError::new(
                Stage::Internal,
                ErrorCode::Internal,
                format!("cannot run git {args:?}: {error}"),
            )
        })
}

fn ensure_repository(repo: &Path) -> Result<()> {
    if !repo.is_dir() {
        return Err(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("repository {} is missing", repo.display()),
        ));
    }
    let output = git(repo, &["rev-parse", "--git-dir"])?;
    if !output.status.success() {
        return Err(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("{} is not a git repository", repo.display()),
        ));
    }
    Ok(())
}

fn absolute_path(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    std::env::current_dir()
        .map(|current| current.join(path))
        .map_err(|error| {
            StageError::new(
                Stage::Internal,
                ErrorCode::Internal,
                format!("cannot resolve the current directory: {error}"),
            )
        })
}
