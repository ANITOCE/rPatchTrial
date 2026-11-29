//! T009: baseline reachability preflight and `git bundle --all` transport
//! verified by a host clone with a detached fixed-commit checkout.

use std::fs;
use std::path::Path;
use std::process::Command;

use rpatchtrial::error::{ErrorCode, Stage};
use rpatchtrial::gitrepo;
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "advice.detachedHead=false",
        ])
        .args(args)
        .env("GIT_AUTHOR_NAME", "rpatchtrial")
        .env("GIT_AUTHOR_EMAIL", "rpatchtrial@example.com")
        .env("GIT_COMMITTER_NAME", "rpatchtrial")
        .env("GIT_COMMITTER_EMAIL", "rpatchtrial@example.com")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .output()
        .unwrap_or_else(|error| panic!("failed to spawn git {args:?}: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_repo(dir: &Path) {
    git(dir, &["init", "-q"]);
}

fn commit_file(dir: &Path, name: &str, contents: &str, message: &str) -> String {
    fs::write(dir.join(name), contents).expect("write file");
    git(dir, &["add", name]);
    git(dir, &["commit", "-q", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

fn repo_with_two_commits() -> (TempDir, String, String) {
    let temp = TempDir::new().expect("tempdir");
    init_repo(temp.path());
    let first = commit_file(
        temp.path(),
        "shipping.py",
        "def fee(): return 800\n",
        "first",
    );
    let second = commit_file(
        temp.path(),
        "shipping.py",
        "def fee(): return 1000\n",
        "second",
    );
    (temp, first, second)
}

#[test]
fn head_commit_is_reachable() {
    let temp = TempDir::new().expect("tempdir");
    init_repo(temp.path());
    let head = commit_file(
        temp.path(),
        "shipping.py",
        "def fee(): return 800\n",
        "first",
    );

    assert_eq!(gitrepo::commit_exists(temp.path(), &head), Ok(true));
    assert_eq!(gitrepo::commit_reachable(temp.path(), &head), Ok(true));
    assert_eq!(gitrepo::verify_baseline(temp.path(), &head), Ok(()));
}

#[test]
fn non_head_commit_is_reachable() {
    let (temp, first, second) = repo_with_two_commits();
    assert_ne!(first, second);
    assert_eq!(gitrepo::verify_baseline(temp.path(), &first), Ok(()));
    assert_eq!(gitrepo::verify_baseline(temp.path(), &second), Ok(()));
}

#[test]
fn missing_commit_is_baseline_missing() {
    let (temp, _, _) = repo_with_two_commits();
    let missing = "1234567890abcdef1234567890abcdef12345678";

    assert_eq!(gitrepo::commit_exists(temp.path(), missing), Ok(false));
    assert_eq!(gitrepo::commit_reachable(temp.path(), missing), Ok(false));
    assert_eq!(
        gitrepo::verify_baseline(temp.path(), missing)
            .err()
            .map(|error| (error.stage, error.code)),
        Some((Stage::TaskInput, Some(ErrorCode::BaselineMissing)))
    );
}

#[test]
fn deleted_branch_commit_is_unreachable() {
    let (temp, first, _) = repo_with_two_commits();
    git(temp.path(), &["checkout", "-q", "-b", "temp"]);
    let orphan = commit_file(temp.path(), "orphan.py", "print('orphan')\n", "orphan");
    git(temp.path(), &["checkout", "-q", "main"]);
    git(temp.path(), &["branch", "-D", "temp"]);

    assert_eq!(
        gitrepo::commit_exists(temp.path(), &orphan),
        Ok(true),
        "the orphaned object still exists"
    );
    assert_eq!(
        gitrepo::commit_reachable(temp.path(), &orphan),
        Ok(false),
        "no ref contains the orphaned commit"
    );
    assert_eq!(
        gitrepo::verify_baseline(temp.path(), &orphan)
            .err()
            .map(|error| (error.stage, error.code)),
        Some((Stage::TaskInput, Some(ErrorCode::BaselineUnreachable)))
    );
    assert_eq!(gitrepo::verify_baseline(temp.path(), &first), Ok(()));
}

#[test]
fn create_bundle_writes_all_refs() {
    let (temp, _, _) = repo_with_two_commits();
    let bundle = temp.path().join("baseline.bundle");

    assert_eq!(gitrepo::create_bundle(temp.path(), &bundle), Ok(()));
    assert!(bundle.is_file(), "bundle file must exist");
    assert!(
        fs::metadata(&bundle).map(|meta| meta.len()).unwrap_or(0) > 0,
        "bundle must not be empty"
    );
}

#[test]
fn bundle_clone_checks_out_non_head_commit() {
    let (temp, first, second) = repo_with_two_commits();
    let bundle = temp.path().join("baseline.bundle");
    assert_eq!(gitrepo::create_bundle(temp.path(), &bundle), Ok(()));

    let clone = temp.path().join("bundle-clone");
    assert_eq!(
        gitrepo::verify_bundle_clone(&bundle, &clone, &first),
        Ok(first.clone()),
        "the clone must be detached at the fixed commit, not at {second}"
    );
    assert_eq!(
        git(&clone, &["rev-parse", "HEAD"]),
        first,
        "HEAD must equal the fixed baseline commit"
    );
}

#[test]
fn bundle_clone_reports_absent_commit_as_unreachable() {
    let (temp, _, _) = repo_with_two_commits();
    let bundle = temp.path().join("baseline.bundle");
    assert_eq!(gitrepo::create_bundle(temp.path(), &bundle), Ok(()));

    let clone = temp.path().join("bundle-clone");
    let missing = "1234567890abcdef1234567890abcdef12345678";
    assert_eq!(
        gitrepo::verify_bundle_clone(&bundle, &clone, missing)
            .err()
            .map(|error| (error.stage, error.code)),
        Some((Stage::TaskInput, Some(ErrorCode::BaselineUnreachable))),
        "a commit absent from the bundle cannot be reached through any ref"
    );
}

#[test]
fn unreachable_commit_is_not_carried_by_the_bundle() {
    let (temp, _, _) = repo_with_two_commits();
    git(temp.path(), &["checkout", "-q", "-b", "temp"]);
    let orphan = commit_file(temp.path(), "orphan.py", "print('orphan')\n", "orphan");
    git(temp.path(), &["checkout", "-q", "main"]);
    git(temp.path(), &["branch", "-D", "temp"]);
    assert_eq!(gitrepo::commit_reachable(temp.path(), &orphan), Ok(false));

    let bundle = temp.path().join("baseline.bundle");
    assert_eq!(gitrepo::create_bundle(temp.path(), &bundle), Ok(()));

    let clone = temp.path().join("bundle-clone");
    assert_eq!(
        gitrepo::verify_bundle_clone(&bundle, &clone, &orphan)
            .err()
            .map(|error| (error.stage, error.code)),
        Some((Stage::TaskInput, Some(ErrorCode::BaselineUnreachable))),
        "bundle --all must not carry unreachable objects"
    );
}

#[test]
fn bare_repository_is_a_valid_baseline_anchor() {
    let (temp, first, _) = repo_with_two_commits();
    let bare = temp.path().join("bare.git");
    let bare_text = bare.to_string_lossy().into_owned();
    git(
        temp.path(),
        &["clone", "-q", "--bare", ".", bare_text.as_str()],
    );

    assert_eq!(
        gitrepo::verify_repository(&bare),
        Ok(()),
        "the approved model accepts a local Git repository, including a bare one"
    );
    assert_eq!(gitrepo::verify_baseline(&bare, &first), Ok(()));

    let bundle = temp.path().join("bare.bundle");
    assert_eq!(gitrepo::create_bundle(&bare, &bundle), Ok(()));
}

#[test]
fn repository_subdirectory_is_not_an_anchor() {
    let (temp, _, _) = repo_with_two_commits();
    let nested = temp.path().join("nested");
    fs::create_dir_all(&nested).expect("nested dir");

    assert_eq!(
        gitrepo::verify_repository(&nested)
            .err()
            .map(|error| (error.stage, error.code)),
        Some((Stage::TaskInput, Some(ErrorCode::AnchorInvalid)))
    );
    assert_eq!(
        gitrepo::verify_repository(temp.path()),
        Ok(()),
        "the repository root stays valid"
    );
}
