//! T029: real-image regrade acceptance.
//!
//! Run explicitly:
//!
//! ```text
//! cargo test --test docker_regrade -- --ignored --nocapture
//! ```
//!
//! Requires Docker Desktop with the local image `rust:1.91.1@sha256:867f…`
//! and the deterministic sample repository (rebuilt when stale).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use rpatchtrial::digest;
use rpatchtrial::docker::{ContainerRunner, DockerCli, ImageInspect, PLATFORM_LINUX_AMD64};
use rpatchtrial::grading::{self, CandidateInput, GradeOutcome, GradeRequest, RegradeRequest};
use rpatchtrial::record::{self, Outcome, RecordKind};

const BASELINE_COMMIT: &str = "c1ee7f8237998c7008d629ca991e26b7b22b71b5";
const IMAGE_REFERENCE: &str = "rust:1.91.1";
const IMAGE_DIGEST: &str =
    "sha256:867f1d1162913c401378a8504fb17fe2032c760dc316448766f150a130204aad";

fn project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn git_output(dir: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "advice.detachedHead=false",
            "-c",
            "core.autocrlf=false",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "gc.auto=0",
        ])
        .args(args)
        .env("GIT_AUTHOR_NAME", "rpatchtrial-regrade")
        .env("GIT_AUTHOR_EMAIL", "regrade@rpatchtrial.local")
        .env("GIT_COMMITTER_NAME", "rpatchtrial-regrade")
        .env("GIT_COMMITTER_EMAIL", "regrade@rpatchtrial.local")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .output()
        .unwrap_or_else(|error| panic!("failed to run git {args:?}: {error}"))
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = git_output(dir, args);
    assert!(
        output.status.success(),
        "git {args:?} failed in {}:\nstdout: {}\nstderr: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stdout).trim(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn head_commit(repo: &Path) -> Option<String> {
    let output = git_output(repo, &["rev-parse", "HEAD"]);
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn build_sample_repo(root: &Path) {
    let script = root.join("scripts/build-sample-repo.ps1");
    let mut diagnostics = Vec::new();
    for shell in ["pwsh", "powershell"] {
        let output = Command::new(shell)
            .current_dir(root)
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&script)
            .output();
        match output {
            Ok(output) if output.status.success() => {
                println!("rebuilt the deterministic sample repository with {shell}");
                return;
            }
            Ok(output) => diagnostics.push(format!(
                "{shell} exited {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )),
            Err(error) => diagnostics.push(format!("{shell}: {error}")),
        }
    }
    panic!(
        "cannot build the deterministic sample repository; run \
         `pwsh -File scripts/build-sample-repo.ps1` manually:\n{}",
        diagnostics.join("\n")
    );
}

fn ensure_sample_repo(root: &Path) -> PathBuf {
    let repo = root.join("target/sample-repos/shipping-threshold");
    let usable = repo.is_dir()
        && git_output(&repo, &["rev-parse", "--git-dir"])
            .status
            .success()
        && head_commit(&repo).as_deref() == Some(BASELINE_COMMIT)
        && git(&repo, &["status", "--porcelain"]).is_empty();
    if !usable {
        build_sample_repo(root);
    }
    assert_eq!(
        head_commit(&repo).as_deref(),
        Some(BASELINE_COMMIT),
        "the sample repository must sit on the deterministic baseline"
    );
    repo
}

fn ensure_docker_image() -> ImageInspect {
    let image = DockerCli::new()
        .inspect_image(IMAGE_REFERENCE)
        .unwrap_or_else(|failure| {
            panic!("the fixed local image {IMAGE_REFERENCE} is unavailable: {failure:?}")
        });
    assert_eq!(
        image.digest().as_deref(),
        Some(IMAGE_DIGEST),
        "the local image must carry the fixed digest"
    );
    assert_eq!(image.platform, PLATFORM_LINUX_AMD64);
    image
}

fn run_grade(task: &Path, patch: &Path, records_dir: &Path) -> GradeOutcome {
    let request = GradeRequest {
        task_file: task.to_path_buf(),
        candidate: CandidateInput::Patch(patch.to_path_buf()),
        records_dir: records_dir.to_path_buf(),
        timeout_seconds: None,
    };
    grading::grade(&request, &DockerCli::new()).expect("grade writes a record")
}

fn run_regrade(
    record_dir: &Path,
    expect: &(String, String, String),
    records_dir: &Path,
) -> GradeOutcome {
    let request = RegradeRequest {
        record_dir: record_dir.to_path_buf(),
        expect_baseline: expect.0.clone(),
        expect_image: expect.1.clone(),
        expect_tests: expect.2.clone(),
        records_dir: records_dir.to_path_buf(),
        timeout_seconds: None,
    };
    grading::regrade(&request, &DockerCli::new()).expect("regrade writes a record")
}

fn file_hashes(dir: &Path) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("cannot read record directory {}: {error}", dir.display()))
    {
        let entry = entry.expect("record entry");
        if entry.file_type().expect("record entry type").is_file() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let bytes = fs::read(entry.path()).expect("read record file");
            entries.push((name, digest::sha256_digest(&bytes)));
        }
    }
    entries.sort();
    entries
}

fn assert_written(outcome: &GradeOutcome) {
    let validation = outcome.record.validate();
    assert_eq!(
        validation,
        Ok(()),
        "record must satisfy the contract rules: {validation:?}"
    );
    let stored = record::read_record(&outcome.record_dir).expect("record.json must be readable");
    assert_eq!(stored, outcome.record, "record.json must round-trip");
    assert_eq!(
        outcome
            .record_dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
        Some(outcome.record.record_id.clone())
    );
}

#[test]
#[ignore = "requires Docker Desktop with the fixed local image and the deterministic sample repository"]
fn repeated_regrades_are_consistent_and_preserve_the_saved_record() {
    let root = project_root();
    let image = ensure_docker_image();
    ensure_sample_repo(&root);
    let task = root.join("tasks/shipping-threshold/task.json");
    let reference = root.join("tasks/shipping-threshold/patches/reference.patch");

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    let records = root
        .join("target/regrade-runs")
        .join(format!("{stamp}-{}", std::process::id()))
        .join("records");
    println!("regrade acceptance records: {}", records.display());
    println!("fixed image: {} ({})", image.id, image.platform);

    let original = run_grade(&task, &reference, &records);
    assert_written(&original);
    assert_eq!(original.exit_code, 0);
    assert_eq!(original.record.outcome, Outcome::Passed);
    assert_eq!(original.record.artifacts.dir, ".");
    let original_dir = records.join(&original.record.record_id);
    assert_eq!(original_dir, original.record_dir);
    let original_hashes = file_hashes(&original_dir);
    let snapshot = original.record.task.clone().expect("task snapshot");
    let expect = (
        snapshot.baseline_commit.clone(),
        snapshot.image_digest.clone(),
        snapshot.tests_digest.clone(),
    );
    println!(
        "original record: {} (exit {}, checks {})",
        original_dir.display(),
        original.exit_code,
        original
            .record
            .checks
            .iter()
            .map(|check| format!("{}:{:?}", check.id, check.status))
            .collect::<Vec<_>>()
            .join(", ")
    );

    let first = run_regrade(&original_dir, &expect, &records);
    let second = run_regrade(&original_dir, &expect, &records);
    for (label, outcome) in [("regrade-1", &first), ("regrade-2", &second)] {
        assert_written(outcome);
        assert_eq!(outcome.exit_code, 0, "{label} exit");
        assert_eq!(outcome.record.outcome, Outcome::Passed, "{label} outcome");
        assert_eq!(outcome.record.kind, RecordKind::Regrade, "{label} kind");
        assert_eq!(
            outcome.record.parent_record_id.as_deref(),
            Some(original.record.record_id.as_str()),
            "{label} parent"
        );
        assert_eq!(outcome.record.task, original.record.task, "{label} task");
        assert_eq!(
            outcome.record.candidate, original.record.candidate,
            "{label} candidate"
        );
        assert_eq!(
            outcome.record.checks, original.record.checks,
            "{label} checks"
        );
        assert_eq!(
            outcome.record.config, original.record.config,
            "{label} timeout"
        );
        assert_eq!(outcome.record.artifacts.dir, ".", "{label} artifacts dir");
        assert!(
            outcome.record.cleanup.attempted,
            "{label} cleanup attempted"
        );
        assert_eq!(
            outcome.record.cleanup.container_removed,
            Some(true),
            "{label} container removed"
        );
        assert_ne!(
            outcome.record.environment.container_id, original.record.environment.container_id,
            "{label} must use a fresh container"
        );
        assert_ne!(
            records.join(&outcome.record.record_id),
            original_dir,
            "{label} must live in a new record directory"
        );
        println!(
            "{label}: record {} exit {} container {:?}",
            outcome.record_dir.display(),
            outcome.exit_code,
            outcome.record.environment.container_id
        );
    }
    assert_ne!(
        first.record.record_id, second.record.record_id,
        "two regrades of one record must create distinct records"
    );
    assert_ne!(first.record_dir, second.record_dir);

    let first_dir = records.join(&first.record.record_id);
    assert_eq!(first_dir, first.record_dir);
    let first_hashes = file_hashes(&first_dir);
    let chained = run_regrade(&first_dir, &expect, &records);
    assert_written(&chained);
    assert_eq!(chained.exit_code, 0);
    assert_eq!(chained.record.outcome, Outcome::Passed);
    assert_eq!(
        chained.record.parent_record_id.as_deref(),
        Some(first.record.record_id.as_str()),
        "a regrade record can be regraded again"
    );
    assert_eq!(
        chained.record.checks, first.record.checks,
        "chained regrade reproduces the checks"
    );
    println!(
        "chained regrade: {} (parent {})",
        chained.record_dir.display(),
        chained.record.parent_record_id.as_deref().unwrap_or("none")
    );

    assert_eq!(
        file_hashes(&original_dir),
        original_hashes,
        "the original record must stay byte-identical"
    );
    assert_eq!(
        file_hashes(&first_dir),
        first_hashes,
        "the first regrade record must stay byte-identical when regraded"
    );
    println!("original record unchanged: {} files", original_hashes.len());
}

#[test]
#[ignore]
fn run_record_regrades_twice_with_the_exact_parent() {
    use rpatchtrial::run::{run, RunRequest};
    use tempfile::TempDir;

    let temp = TempDir::new().unwrap();
    let records = temp.path().join("runs");
    let request = RunRequest {
        task_file: project_root().join("tasks/shipping-threshold/task.json"),
        config_file: project_root().join("tasks/shipping-threshold/run-config.example.json"),
        records_dir: records.clone(),
        model_script: Some(
            project_root()
                .join("tasks/shipping-threshold/fixtures/agent-scripts/fix-and-commit.json"),
        ),
    };
    let runner = DockerCli::new();
    let run_outcome = run(&request, &runner).expect("scripted run writes a record");
    assert_eq!(run_outcome.exit_code, 0, "{:?}", run_outcome.record.error);
    let binding = run_outcome.record.grading.as_ref().expect("grading");
    assert!(binding.regradable, "{:?}", binding.regradable_reason);
    let parent_id = binding.record_id.clone().expect("record id");
    let parent_dir = PathBuf::from(binding.record_dir.as_ref().expect("record dir"));
    let before = fs::read(parent_dir.join("record.json")).expect("parent record");
    let parent = record::read_record(&parent_dir).expect("parent parses");
    let task = parent.task.as_ref().expect("task snapshot");

    let make_request = || RegradeRequest {
        record_dir: parent_dir.clone(),
        expect_baseline: task.baseline_commit.clone(),
        expect_image: task.image_digest.clone(),
        expect_tests: task.tests_digest.clone(),
        records_dir: records.clone(),
        timeout_seconds: None,
    };
    let first = grading::regrade(&make_request(), &runner).expect("first regrade");
    let second = grading::regrade(&make_request(), &runner).expect("second regrade");
    assert_eq!(first.exit_code, 0);
    assert_eq!(second.exit_code, 0);
    assert_eq!(
        first.record.parent_record_id.as_deref(),
        Some(parent_id.as_str())
    );
    assert_eq!(
        second.record.parent_record_id.as_deref(),
        Some(parent_id.as_str())
    );
    assert_ne!(first.record.record_id, second.record.record_id);
    assert_eq!(first.record.outcome, Outcome::Passed);
    assert_eq!(second.record.outcome, Outcome::Passed);
    assert_eq!(first.record.checks, second.record.checks);
    assert_eq!(
        fs::read(parent_dir.join("record.json")).expect("parent record after"),
        before
    );
}
