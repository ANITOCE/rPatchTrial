//! Verifies the shipping-threshold development-test contract without Docker.
//!
//! The baseline must reproduce the defect: its committed development test
//! fails until `patches/reference.patch` fixes the fee implementation.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{json, Value};
use tempfile::TempDir;

fn project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn task_assets() -> PathBuf {
    project_root().join("tasks/shipping-threshold")
}

fn git(dir: &Path, args: &[&str]) -> Output {
    let output = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.hooksPath=",
            "-c",
            "init.defaultBranch=main",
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
        "git {args:?} failed:\n{}",
        combined(&output)
    );
    output
}

fn combined(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn copy_repo_src(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).expect("copy destination");
    for entry in fs::read_dir(source).expect("read repo-src") {
        let entry = entry.expect("repo-src entry");
        let target = destination.join(entry.file_name());
        if entry.path().is_dir() {
            copy_repo_src(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy repo-src file");
        }
    }
}

fn python_program() -> Option<&'static str> {
    ["python", "python3"].into_iter().find(|candidate| {
        Command::new(candidate)
            .arg("--version")
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    })
}

fn run_development_tests(python: &str, repo: &Path) -> Output {
    Command::new(python)
        .current_dir(repo)
        .args(["-B", "-m", "unittest", "-q", "test_shipping"])
        .env("PYTHONPATH", repo)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .expect("run development tests")
}

#[test]
fn developer_tests_reproduce_the_defect_and_pass_after_the_reference_patch() {
    let assets = task_assets();
    let task: Value =
        serde_json::from_slice(&fs::read(assets.join("task.json")).expect("read task.json"))
            .expect("parse task.json");
    assert_eq!(task["taskId"], json!("shipping-threshold"));
    assert_eq!(task["taskVersion"], json!("1.0.0"));
    assert_eq!(task["allowedPaths"], json!(["shipping.py"]));

    let Some(python) = python_program() else {
        eprintln!("skipping developer-test contract: neither `python` nor `python3` is on PATH");
        return;
    };

    let temp = TempDir::new().expect("tempdir");
    let repo = temp.path().join("repo");
    copy_repo_src(&assets.join("repo-src"), &repo);
    git(&repo, &["init", "--quiet"]);
    git(&repo, &["add", "--all"]);
    git(
        &repo,
        &[
            "commit",
            "--quiet",
            "--no-verify",
            "-m",
            "Add shipping fee calculation",
        ],
    );

    let baseline = run_development_tests(python, &repo);
    let output = combined(&baseline);
    assert!(
        !baseline.status.success(),
        "baseline development tests must fail:\n{output}"
    );
    assert!(
        output.contains("5000"),
        "baseline failure must mention the 5000 cent expectation:\n{output}"
    );
    assert!(
        output.contains("AssertionError: 800 != 0"),
        "baseline failure must show the charged fee at the threshold:\n{output}"
    );
    assert!(
        output.contains("FAILED"),
        "baseline output must report a failing test:\n{output}"
    );

    let patch = assets.join("patches/reference.patch");
    git(&repo, &["apply", patch.to_str().expect("patch path")]);
    let changed = combined(&git(&repo, &["diff", "--name-only"]));
    assert_eq!(
        changed.trim(),
        "shipping.py",
        "the reference patch must only change the implementation"
    );

    let reference = run_development_tests(python, &repo);
    let output = combined(&reference);
    assert!(
        reference.status.success(),
        "development tests must pass after reference.patch:\n{output}"
    );
    assert!(
        output.contains("Ran 3 tests"),
        "reference run must execute all three development tests:\n{output}"
    );
}
