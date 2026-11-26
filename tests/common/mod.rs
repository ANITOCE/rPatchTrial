//! Shared fixtures for the US1 flow and CLI contract tests.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rpatchtrial::digest;
use rpatchtrial::docker::{FakeExec, FakeRunner};
use rpatchtrial::grading::{CandidateInput, GradeRequest};
use serde_json::{json, Value};
use tempfile::TempDir;

/// Digest carried by [`FakeRunner`]'s default image.
pub fn default_image_digest() -> String {
    format!("sha256:{}", "9".repeat(64))
}

pub fn digest(hex_char: char) -> String {
    format!("sha256:{}", hex_char.to_string().repeat(64))
}

pub fn git(dir: &Path, args: &[&str]) -> String {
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

pub fn init_repo(dir: &Path) {
    fs::create_dir_all(dir).expect("repository directory");
    git(dir, &["init", "-q"]);
}

pub fn commit_file(dir: &Path, name: &str, contents: &str, message: &str) -> String {
    let path = dir.join(name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("file parent");
    }
    fs::write(&path, contents).expect("write file");
    git(dir, &["add", name]);
    git(dir, &["commit", "-q", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A complete `shipping-threshold` style task with a real one-commit baseline
/// repository and a materials directory whose digest matches `task.json`.
pub struct TaskFixture {
    pub temp: TempDir,
    pub root: PathBuf,
    pub task_file: PathBuf,
    pub repo: PathBuf,
    pub materials: PathBuf,
    pub commit: String,
    pub image_digest: String,
}

impl TaskFixture {
    pub fn new() -> Self {
        let temp = TempDir::new().expect("tempdir");
        let root = temp.path().to_path_buf();
        let repo = root.join("repo-src");
        init_repo(&repo);
        let commit = commit_file(
            &repo,
            "src/shipping.py",
            "def shipping_fee_cents(total):\n    if total > 5000:\n        return 0\n    return 800\n",
            "baseline",
        );
        let materials = root.join("grading");
        fs::create_dir_all(&materials).expect("materials directory");
        fs::write(
            materials.join("run_checks.py"),
            "import sys\nprint('checks')\n",
        )
        .expect("materials file");
        let image_digest = default_image_digest();
        let fixture = Self {
            temp,
            task_file: root.join("task.json"),
            root,
            repo,
            materials,
            commit,
            image_digest,
        };
        fs::write(
            fixture.root.join("problem.md"),
            "# Problem\n\nFix the fee.\n",
        )
        .expect("problem statement");
        fixture.write_task_json(&fixture.task_value());
        fixture
    }

    /// A valid task document pointing at this fixture's repository.
    pub fn task_value(&self) -> Value {
        let tests_digest = digest::materials_digest(&self.materials).expect("materials digest");
        json!({
            "schemaVersion": 1,
            "taskId": "shipping-threshold",
            "taskVersion": "1.0.0",
            "problemStatement": "problem.md",
            "baseline": { "repository": "repo-src", "commit": self.commit },
            "image": {
                "reference": "rust:1.91.1",
                "digest": self.image_digest,
                "platform": "linux/amd64"
            },
            "grading": {
                "materialsDir": "grading",
                "testsDigest": tests_digest,
                "entrypoint": ["python3", "/grading/run_checks.py", "{results}"],
                "resultsPath": "/workspace/results.jsonl",
                "workspace": "/workspace",
                "worktree": "/workspace/repo"
            },
            "expectedChecks": [
                { "id": "goal-5000", "kind": "goal", "description": "fee at 5000" },
                { "id": "regression-4999", "kind": "regression", "description": "fee at 4999" },
                { "id": "regression-5001", "kind": "regression", "description": "fee at 5001" }
            ],
            "allowedPaths": ["src/shipping.py"],
            "timeouts": { "gradingSeconds": 600 },
            "budgets": { "agentWallClockSeconds": 900, "maxModelRequests": 40 }
        })
    }

    pub fn write_task_json(&self, value: &Value) {
        let bytes = serde_json::to_vec_pretty(value).expect("serialize task");
        fs::write(&self.task_file, bytes).expect("write task.json");
    }

    pub fn write_task_raw(&self, contents: &str) {
        fs::write(&self.task_file, contents).expect("write task.json");
    }

    pub fn records_dir(&self) -> PathBuf {
        self.root.join("runs")
    }

    pub fn write_patch(&self, name: &str, contents: &str) -> PathBuf {
        let dir = self.root.join("patches");
        fs::create_dir_all(&dir).expect("patch directory");
        let path = dir.join(name);
        fs::write(&path, contents).expect("write patch");
        path
    }

    pub fn request(&self, candidate: CandidateInput) -> GradeRequest {
        GradeRequest {
            task_file: self.task_file.clone(),
            candidate,
            records_dir: self.records_dir(),
            timeout_seconds: None,
        }
    }

    pub fn baseline_request(&self) -> GradeRequest {
        self.request(CandidateInput::Baseline)
    }

    pub fn patch_request(&self, patch: &Path) -> GradeRequest {
        self.request(CandidateInput::Patch(patch.to_path_buf()))
    }
}

pub const APPLICABLE_PATCH: &str = "diff --git a/src/shipping.py b/src/shipping.py\nindex 1111111..2222222 100644\n--- a/src/shipping.py\n+++ b/src/shipping.py\n@@ -1,4 +1,4 @@\n def shipping_fee_cents(total):\n-    if total > 5000:\n+    if total >= 5000:\n         return 0\n     return 800\n";

pub const OUT_OF_SCOPE_PATCH: &str = "diff --git a/tests/test_shipping.py b/tests/test_shipping.py\nindex 3333333..4444444 100644\n--- a/tests/test_shipping.py\n+++ b/tests/test_shipping.py\n@@ -1 +1 @@\n-assert 1 == 1\n+assert 2 == 2\n";

pub const NOT_APPLICABLE_PATCH: &str = "diff --git a/src/shipping.py b/src/shipping.py\nindex 1111111..9999999 100644\n--- a/src/shipping.py\n+++ b/src/shipping.py\n@@ -1 +1 @@\n-this line does not exist\n+this line is inserted\n";

pub const BLANK_PATCH: &str = "  \r\n\t\n";

pub fn results_all_pass() -> String {
    [
        r#"{"id":"goal-5000","status":"pass","detail":"fee at 5000"}"#,
        r#"{"id":"regression-4999","status":"pass"}"#,
        r#"{"id":"regression-5001","status":"pass"}"#,
    ]
    .join("\n")
        + "\n"
}

pub fn results_with_failure() -> String {
    [
        r#"{"id":"goal-5000","status":"pass"}"#,
        r#"{"id":"regression-4999","status":"fail","detail":"4999 charged"}"#,
        r#"{"id":"regression-5001","status":"pass"}"#,
    ]
    .join("\n")
        + "\n"
}

/// Runner that is ready, returns `results` from `read_file`, and reports
/// `commit` for the container-side `git rev-parse HEAD` check.
pub fn fake_runner(commit: &str, results: &str) -> FakeRunner {
    FakeRunner::ready()
        .with_container_id("fake-container")
        .with_exec(FakeExec::stdout("rev-parse", format!("{commit}\n")))
        .with_result_bytes(results.as_bytes().to_vec())
}

pub fn fake_runner_with_container(commit: &str, results: &str, container_id: &str) -> FakeRunner {
    fake_runner(commit, results).with_container_id(container_id)
}
