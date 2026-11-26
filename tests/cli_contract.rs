//! T016: CLI contract for `grade`, `task validate`, exit codes and output.
//!
//! Commands run through [`cli::run_args`] with a [`FakeRunner`]; the binary is
//! only exercised on paths that fail before any container work.

mod common;

use std::fs;
use std::path::Path;

use common::{
    fake_runner, results_all_pass, results_with_failure, TaskFixture, BLANK_PATCH,
    OUT_OF_SCOPE_PATCH,
};
use rpatchtrial::cli::{self, CommandOutput, EXIT_FATAL, EXIT_USAGE};
use rpatchtrial::docker::FakeRunner;
use rpatchtrial::error::{ErrorCode, Stage};
use rpatchtrial::record::{Cleanup, GradeRecord, Outcome};
use serde_json::{json, Value};

fn path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn run(args: &[&str], runner: &FakeRunner) -> CommandOutput {
    cli::run_args(args.iter().copied(), runner)
}

fn parse_record(output: &CommandOutput) -> GradeRecord {
    serde_json::from_str(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "--json stdout must be one GradeRecord ({error}):\n{}",
            output.stdout
        )
    })
}

fn parse_json(output: &CommandOutput) -> Value {
    serde_json::from_str(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "--json stdout must be one JSON value ({error}):\n{}",
            output.stdout
        )
    })
}

/// Both commands must report broken task anchors as `task-input`/`anchor-invalid`
/// without creating a container or attempting cleanup.
fn assert_anchor_invalid(fixture: &TaskFixture, runner: &FakeRunner) {
    let task = path(&fixture.task_file);

    let json = run(
        &["rpatchtrial", "task", "validate", "--task", &task, "--json"],
        runner,
    );
    assert_eq!(json.exit_code, 2, "stderr: {}", json.stderr);
    let value = parse_json(&json);
    assert_eq!(value["valid"], json!(false));
    assert_eq!(value["stage"], json!("task-input"));
    assert_eq!(value["code"], json!("anchor-invalid"));

    let human = run(
        &["rpatchtrial", "task", "validate", "--task", &task],
        runner,
    );
    assert_eq!(human.exit_code, 2);
    for expected in ["stage: task-input", "code: anchor-invalid", "error: "] {
        assert!(
            human.stdout.contains(expected),
            "missing {expected:?} in:\n{}",
            human.stdout
        );
    }

    let graded = run(
        &[
            "rpatchtrial",
            "grade",
            "--task",
            &task,
            "--baseline",
            "--records-dir",
            &path(&fixture.records_dir()),
            "--json",
        ],
        runner,
    );
    assert_eq!(graded.exit_code, 2, "stderr: {}", graded.stderr);
    let record = parse_record(&graded);
    assert_eq!(record.validate(), Ok(()));
    assert_eq!(record.outcome, Outcome::Error);
    assert_eq!(record.stage, Some(Stage::TaskInput));
    assert_eq!(
        record.error.as_ref().and_then(|error| error.code),
        Some(ErrorCode::AnchorInvalid)
    );
    assert!(
        record.task.is_some(),
        "the task file parsed; only an anchor is broken"
    );
    assert!(
        record.checks.iter().all(|check| !check.executed),
        "no check may run without a container"
    );
    for fact in [
        record.environment.docker_context.as_deref(),
        record.environment.docker_server_version.as_deref(),
        record.environment.image_id.as_deref(),
        record.environment.image_platform.as_deref(),
        record.environment.baseline_sha.as_deref(),
        record.environment.container_id.as_deref(),
    ] {
        assert_eq!(fact, None, "anchor failures have no container facts");
    }
    assert_eq!(record.cleanup, Cleanup::not_attempted());
}

#[test]
fn grade_requires_exactly_one_candidate_source() {
    let fixture = TaskFixture::new();
    let task = path(&fixture.task_file);
    let patch = path(&fixture.write_patch("applicable.patch", common::APPLICABLE_PATCH));
    let runner = fake_runner(&fixture.commit, &results_all_pass());

    let none = run(
        &["rpatchtrial", "grade", "--task", &task, "--json"],
        &runner,
    );
    assert_eq!(none.exit_code, EXIT_USAGE, "candidate source is required");
    assert!(!none.stderr.is_empty());
    assert!(none.stdout.is_empty());

    let both = run(
        &[
            "rpatchtrial",
            "grade",
            "--task",
            &task,
            "--candidate",
            &patch,
            "--baseline",
        ],
        &runner,
    );
    assert_eq!(both.exit_code, EXIT_USAGE);
    assert!(both.stderr.contains("cannot be used with"));

    let missing_task = run(&["rpatchtrial", "grade", "--baseline"], &runner);
    assert_eq!(missing_task.exit_code, EXIT_USAGE);

    let zero_timeout = run(
        &[
            "rpatchtrial",
            "grade",
            "--task",
            &task,
            "--baseline",
            "--timeout",
            "0",
        ],
        &runner,
    );
    assert_eq!(zero_timeout.exit_code, EXIT_USAGE);
}

#[test]
fn empty_argument_values_are_usage_errors() {
    let fixture = TaskFixture::new();
    let task = path(&fixture.task_file);
    let runner = fake_runner(&fixture.commit, &results_all_pass());

    for args in [
        vec!["rpatchtrial", "grade", "--task", "", "--baseline"],
        vec![
            "rpatchtrial",
            "grade",
            "--task",
            task.as_str(),
            "--candidate",
            "",
        ],
        vec![
            "rpatchtrial",
            "grade",
            "--task",
            task.as_str(),
            "--baseline",
            "--records-dir",
            "",
        ],
        vec![
            "rpatchtrial",
            "regrade",
            "--record",
            "runs/x",
            "--expect-baseline",
            "",
            "--expect-image",
            "sha256:a",
            "--expect-tests",
            "sha256:b",
        ],
    ] {
        let output = run(&args, &runner);
        assert_eq!(
            output.exit_code, EXIT_USAGE,
            "expected usage error for {args:?}: {}",
            output.stderr
        );
    }
}

#[test]
fn grade_json_output_is_a_single_record() {
    let fixture = TaskFixture::new();
    let runner = fake_runner(&fixture.commit, &results_all_pass());

    let output = run(
        &[
            "rpatchtrial",
            "grade",
            "--task",
            &path(&fixture.task_file),
            "--baseline",
            "--records-dir",
            &path(&fixture.records_dir()),
            "--json",
        ],
        &runner,
    );
    assert_eq!(output.exit_code, 0, "stderr: {}", output.stderr);
    assert!(output.stderr.is_empty());
    let record = parse_record(&output);
    assert_eq!(record.outcome, Outcome::Passed);
    assert_eq!(record.artifacts.dir, ".");
    assert!(fixture
        .records_dir()
        .join(&record.record_id)
        .join("record.json")
        .is_file());
}

#[test]
fn grade_human_summary_reports_evidence() {
    let fixture = TaskFixture::new();
    let runner = fake_runner(&fixture.commit, &results_all_pass());

    let output = run(
        &[
            "rpatchtrial",
            "grade",
            "--task",
            &path(&fixture.task_file),
            "--baseline",
            "--records-dir",
            &path(&fixture.records_dir()),
        ],
        &runner,
    );
    assert_eq!(output.exit_code, 0, "stderr: {}", output.stderr);
    for expected in [
        "record: ",
        "task: shipping-threshold 1.0.0",
        "baseline: ",
        "image: ",
        "container: ",
        "candidate: baseline",
        "checks:",
        "goal-5000",
        "regression-4999",
        "regression-5001",
        "outcome: passed",
    ] {
        assert!(
            output.stdout.contains(expected),
            "missing {expected:?} in:\n{}",
            output.stdout
        );
    }
}

#[test]
fn grade_reports_failed_candidates_and_phase_errors() {
    let fixture = TaskFixture::new();
    let failing = run(
        &[
            "rpatchtrial",
            "grade",
            "--task",
            &path(&fixture.task_file),
            "--baseline",
            "--records-dir",
            &path(&fixture.records_dir()),
            "--json",
        ],
        &fake_runner(&fixture.commit, &results_with_failure()),
    );
    assert_eq!(failing.exit_code, 1);
    let record = parse_record(&failing);
    assert_eq!(record.outcome, Outcome::Failed);
    assert_eq!(record.stage, None);

    let mut malformed = fixture.task_value();
    malformed["baseline"]["commit"] = json!("not-a-sha");
    fixture.write_task_json(&malformed);
    let par = run(
        &[
            "rpatchtrial",
            "grade",
            "--task",
            &path(&fixture.task_file),
            "--baseline",
            "--records-dir",
            &path(&fixture.records_dir()),
            "--json",
        ],
        &FakeRunner::ready(),
    );
    assert_eq!(par.exit_code, 2, "stderr: {}", par.stderr);
    let record = parse_record(&par);
    assert_eq!(record.outcome, Outcome::Error);
    assert_eq!(record.stage, Some(Stage::TaskInput));
    assert_eq!(
        record.error.as_ref().and_then(|error| error.code),
        Some(ErrorCode::TaskSchema)
    );
    assert!(record.task.is_none());
    assert!(record.checks.is_empty());

    fixture.write_task_raw("{ not json");
    let human = run(
        &[
            "rpatchtrial",
            "grade",
            "--task",
            &path(&fixture.task_file),
            "--baseline",
            "--records-dir",
            &path(&fixture.records_dir()),
        ],
        &FakeRunner::ready(),
    );
    assert_eq!(human.exit_code, 2);
    for expected in [
        "task: unknown",
        "checks: (none)",
        "outcome: error",
        "stage: task-input",
        "code: task-parse",
        "error: ",
    ] {
        assert!(
            human.stdout.contains(expected),
            "missing {expected:?} in:\n{}",
            human.stdout
        );
    }
}

#[test]
fn blank_patch_is_accepted_and_graded_as_baseline() {
    let fixture = TaskFixture::new();
    let blank = fixture.write_patch("blank.patch", BLANK_PATCH);
    let output = run(
        &[
            "rpatchtrial",
            "grade",
            "--task",
            &path(&fixture.task_file),
            "--candidate",
            &path(&blank),
            "--records-dir",
            &path(&fixture.records_dir()),
            "--json",
        ],
        &fake_runner(&fixture.commit, &results_all_pass()),
    );
    assert_eq!(output.exit_code, 0, "stderr: {}", output.stderr);
    let record = parse_record(&output);
    let candidate = record.candidate.expect("candidate");
    assert_eq!(candidate.kind, rpatchtrial::record::CandidateKind::Baseline);
    assert_eq!(candidate.file_name, None);
}

#[test]
fn patch_scope_failure_is_failed_not_error() {
    let fixture = TaskFixture::new();
    let patch = fixture.write_patch("out-of-scope.patch", OUT_OF_SCOPE_PATCH);
    let output = run(
        &[
            "rpatchtrial",
            "grade",
            "--task",
            &path(&fixture.task_file),
            "--candidate",
            &path(&patch),
            "--records-dir",
            &path(&fixture.records_dir()),
        ],
        &fake_runner(&fixture.commit, ""),
    );
    assert_eq!(output.exit_code, 1);
    for expected in [
        "outcome: failed",
        "stage: patch-scope",
        "code: path-not-allowed",
    ] {
        assert!(
            output.stdout.contains(expected),
            "missing {expected:?} in:\n{}",
            output.stdout
        );
    }
    assert!(
        !output.stdout.contains("outcome: error"),
        "patch-scope is a candidate failure, not a phase error"
    );
}

#[test]
fn task_validate_json_success_matches_contract() {
    let fixture = TaskFixture::new();
    let runner = rpatchtrial::docker::FakeRunner {
        failure: Some(rpatchtrial::docker::FakeFailure::Start),
        ..fake_runner(&fixture.commit, &results_all_pass())
    };
    let output = run(
        &[
            "rpatchtrial",
            "task",
            "validate",
            "--task",
            &path(&fixture.task_file),
            "--json",
        ],
        &runner,
    );
    assert_eq!(output.exit_code, 0, "stderr: {}", output.stderr);
    let value = parse_json(&output);
    assert_eq!(value["valid"], json!(true));
    assert_eq!(value["taskId"], json!("shipping-threshold"));
    assert_eq!(value["taskVersion"], json!("1.0.0"));
    assert_eq!(value["baselineCommit"], json!(fixture.commit));
    assert_eq!(
        value["image"],
        json!({
            "reference": "rust:1.91.1",
            "digest": fixture.image_digest,
            "platform": "linux/amd64"
        })
    );
    let expected_digest =
        rpatchtrial::digest::materials_digest(&fixture.materials).expect("materials digest");
    assert_eq!(value["testsDigest"], json!(expected_digest));
    assert_eq!(
        value["expectedChecks"],
        json!(["goal-5000", "regression-4999", "regression-5001"])
    );
    assert!(
        !fixture.records_dir().exists(),
        "task validate must not write records"
    );

    let human = run(
        &[
            "rpatchtrial",
            "task",
            "validate",
            "--task",
            &path(&fixture.task_file),
        ],
        &runner,
    );
    assert_eq!(human.exit_code, 0);
    assert!(human.stdout.contains("valid: shipping-threshold 1.0.0"));
}

#[test]
fn task_validate_json_failure_matches_contract() {
    let fixture = TaskFixture::new();
    let runner = fake_runner(&fixture.commit, &results_all_pass());
    let missing = fixture.root.join("missing-task.json");

    let output = run(
        &[
            "rpatchtrial",
            "task",
            "validate",
            "--task",
            &path(&missing),
            "--json",
        ],
        &runner,
    );
    assert_eq!(output.exit_code, 2);
    let value = parse_json(&output);
    assert_eq!(value["valid"], json!(false));
    assert_eq!(value["stage"], json!("task-input"));
    assert_eq!(value["code"], json!("task-unreadable"));
    assert!(value["error"].as_str().is_some_and(|text| !text.is_empty()));
    assert_eq!(
        value.as_object().expect("object").len(),
        4,
        "failure JSON has exactly the contract keys"
    );

    let mut bad_platform = fixture.task_value();
    bad_platform["image"]["platform"] = json!("linux/arm64");
    fixture.write_task_json(&bad_platform);
    let output = run(
        &[
            "rpatchtrial",
            "task",
            "validate",
            "--task",
            &path(&fixture.task_file),
            "--json",
        ],
        &runner,
    );
    assert_eq!(output.exit_code, 2);
    let value = parse_json(&output);
    assert_eq!(value["stage"], json!("task-input"));
    assert_eq!(value["code"], json!("task-schema"));
    assert!(
        fixture.task_file.is_file(),
        "validation failures leave the task file untouched"
    );

    fixture.write_task_json(&fixture.task_value());
    let mut no_image = fake_runner(&fixture.commit, "");
    no_image.image = None;
    let output = run(
        &[
            "rpatchtrial",
            "task",
            "validate",
            "--task",
            &path(&fixture.task_file),
            "--json",
        ],
        &no_image,
    );
    assert_eq!(output.exit_code, 2);
    let value = parse_json(&output);
    assert_eq!(value["stage"], json!("task-input"));
    assert_eq!(value["code"], json!("image-missing"));

    let mismatched =
        fake_runner(&fixture.commit, "").with_image(rpatchtrial::docker::ImageInspect {
            id: common::digest('1'),
            repo_digests: vec![format!("rust@{}", fixture.image_digest)],
            platform: "linux/arm64".to_string(),
        });
    let output = run(
        &[
            "rpatchtrial",
            "task",
            "validate",
            "--task",
            &path(&fixture.task_file),
            "--json",
        ],
        &mismatched,
    );
    assert_eq!(output.exit_code, 2);
    let value = parse_json(&output);
    assert_eq!(value["stage"], json!("task-input"));
    assert_eq!(value["code"], json!("image-platform-mismatch"));
}

#[test]
fn broken_task_anchors_are_anchor_invalid_for_validate_and_grade() {
    let fixture = TaskFixture::new();
    let runner = fake_runner(&fixture.commit, &results_all_pass());
    let problem = fixture.root.join("problem.md");
    assert!(
        problem.is_file(),
        "the fixture ships the problem statement the task points at"
    );

    fs::remove_file(&problem).expect("remove problem statement");
    assert_anchor_invalid(&fixture, &runner);
    fs::write(&problem, "# Problem\n").expect("restore problem statement");

    let repo = fixture.root.join("repo-src");
    let moved = fixture.root.join("repo-src-moved");
    fs::rename(&repo, &moved).expect("move the baseline repository");
    assert_anchor_invalid(&fixture, &runner);
    fs::rename(&moved, &repo).expect("restore the baseline repository");

    let validate = run(
        &[
            "rpatchtrial",
            "task",
            "validate",
            "--task",
            &path(&fixture.task_file),
            "--json",
        ],
        &runner,
    );
    assert_eq!(
        validate.exit_code, 0,
        "restored anchors validate again: {}",
        validate.stdout
    );
}

#[test]
fn record_lock_conflict_exits_two_and_records_the_conflict() {
    let fixture = TaskFixture::new();
    let records = fixture.records_dir();
    fs::create_dir_all(&records).expect("records dir");
    fs::write(records.join(".lock"), "pid=1\n").expect("lock file");

    let output = run(
        &[
            "rpatchtrial",
            "grade",
            "--task",
            &path(&fixture.task_file),
            "--baseline",
            "--records-dir",
            &path(&records),
            "--json",
        ],
        &fake_runner(&fixture.commit, &results_all_pass()),
    );
    assert_eq!(output.exit_code, 2);
    let value = parse_json(&output);
    assert_eq!(value["kind"], json!("grade"));
    assert_eq!(value["outcome"], json!("error"));
    assert_eq!(value["stage"], json!("internal"));
    assert_eq!(value["error"]["stage"], json!("internal"));
    assert_eq!(value["error"]["code"], json!("record-lock-conflict"));
    assert_eq!(value["task"], Value::Null);
    assert_eq!(value["candidate"], Value::Null);
    assert_eq!(value["checks"], json!([]));
    assert_eq!(value["config"]["timeoutSeconds"], Value::Null);
    assert_eq!(value["cleanup"]["attempted"], json!(false));
    assert_eq!(value["cleanup"]["containerRemoved"], Value::Null);
    assert_eq!(value["environment"]["containerId"], Value::Null);
    assert!(
        output.stderr.is_empty(),
        "the internal record carries no warnings: {}",
        output.stderr
    );
    assert_eq!(
        fs::read_dir(&records).expect("read records").count(),
        2,
        "the lock file and the internal record directory remain"
    );
    let record_dirs = fs::read_dir(&records)
        .expect("read records")
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().is_dir())
        .count();
    assert_eq!(record_dirs, 1, "the conflict must write exactly one record");
}

#[test]
fn unwritable_records_dir_exits_seventy() {
    let fixture = TaskFixture::new();
    let blocker = fixture.root.join("records-file");
    fs::write(&blocker, "not a directory").expect("blocker");

    let output = run(
        &[
            "rpatchtrial",
            "grade",
            "--task",
            &path(&fixture.task_file),
            "--baseline",
            "--records-dir",
            &path(&blocker),
        ],
        &fake_runner(&fixture.commit, &results_all_pass()),
    );
    assert_eq!(output.exit_code, EXIT_FATAL);
    assert!(output.stdout.is_empty());
    assert!(
        output.stderr.contains("record"),
        "the fatal error must explain the unwritable record: {}",
        output.stderr
    );
}

#[test]
fn binary_maps_usage_help_and_validation_exit_codes() {
    let binary = env!("CARGO_BIN_EXE_rpatchtrial");

    let usage = std::process::Command::new(binary)
        .arg("grade")
        .arg("--baseline")
        .output()
        .expect("run binary");
    assert_eq!(usage.status.code(), Some(EXIT_USAGE));
    assert!(!usage.stderr.is_empty());

    let help = std::process::Command::new(binary)
        .arg("--help")
        .output()
        .expect("run binary");
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&help.stdout).contains("grade"));

    let temp = tempfile::TempDir::new().expect("tempdir");
    let missing = temp.path().join("missing.json");
    let validate = std::process::Command::new(binary)
        .args(["task", "validate", "--task"])
        .arg(&missing)
        .arg("--json")
        .output()
        .expect("run binary");
    assert_eq!(validate.status.code(), Some(2));
    let value: Value = serde_json::from_slice(&validate.stdout).expect("failure JSON on stdout");
    assert_eq!(value["valid"], json!(false));
    assert_eq!(value["stage"], json!("task-input"));
    assert_eq!(value["code"], json!("task-unreadable"));

    let regrade = std::process::Command::new(binary)
        .args(["regrade", "--record", "runs/x"])
        .output()
        .expect("run binary");
    assert_eq!(
        regrade.status.code(),
        Some(EXIT_USAGE),
        "missing regrade expectations are a usage error"
    );
}
