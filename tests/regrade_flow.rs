//! T028: regrade input checks, snapshot anchoring and repeatability.
//!
//! The deterministic [`FakeRunner`] keeps every regrade case container-free;
//! the real-image acceptance test lives in `tests/docker_regrade.rs`.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{commit_file, fake_runner, git, results_all_pass, TaskFixture, APPLICABLE_PATCH};
use rpatchtrial::cli::{self, EXIT_USAGE};
use rpatchtrial::digest;
use rpatchtrial::docker::{
    CommandFailure, ContainerId, ContainerRunner, ContainerSpec, ExecOutput, FakeRunner,
    ImageInspect, ProbeReport, PLATFORM_LINUX_AMD64,
};
use rpatchtrial::error::{ErrorCode, Stage};
use rpatchtrial::grading::{self, GradeOutcome, RegradeRequest};
use rpatchtrial::record::{self, Cleanup, Outcome, RecordKind};
use rpatchtrial::task;
use serde_json::{json, Value};

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn runner(fixture: &TaskFixture) -> FakeRunner {
    fake_runner(&fixture.commit, &results_all_pass())
}

fn expected_tests(fixture: &TaskFixture) -> String {
    digest::materials_digest(&fixture.materials).expect("materials digest")
}

fn write_candidate(fixture: &TaskFixture) -> PathBuf {
    fixture.write_patch("candidate.patch", APPLICABLE_PATCH)
}

fn grade_patch(fixture: &TaskFixture) -> GradeOutcome {
    let patch = write_candidate(fixture);
    grading::grade(&fixture.patch_request(&patch), &runner(fixture)).expect("grade writes a record")
}

fn grade_baseline(fixture: &TaskFixture) -> GradeOutcome {
    grading::grade(&fixture.baseline_request(), &runner(fixture)).expect("grade writes a record")
}

fn regrade_request(fixture: &TaskFixture, record_dir: &Path) -> RegradeRequest {
    RegradeRequest {
        record_dir: record_dir.to_path_buf(),
        expect_baseline: fixture.commit.clone(),
        expect_image: fixture.image_digest.clone(),
        expect_tests: expected_tests(fixture),
        records_dir: fixture.records_dir(),
        timeout_seconds: None,
    }
}

fn run_regrade(request: &RegradeRequest, runner: &dyn ContainerRunner) -> GradeOutcome {
    grading::regrade(request, runner).expect("regrade writes a record")
}

fn regrade(fixture: &TaskFixture, record_dir: &Path) -> GradeOutcome {
    run_regrade(&regrade_request(fixture, record_dir), &runner(fixture))
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("copy directory");
    for entry in fs::read_dir(from).expect("read copy source") {
        let entry = entry.expect("copy entry");
        let source = entry.path();
        let target = to.join(entry.file_name());
        if entry.file_type().expect("copy entry type").is_dir() {
            copy_tree(&source, &target);
        } else {
            fs::copy(&source, &target).expect("copy file");
        }
    }
}

/// Copies a record while keeping its leaf name, as the contract requires.
fn copy_record(fixture: &TaskFixture, source: &Path, label: &str) -> PathBuf {
    let leaf = source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .expect("record directory has a name");
    let target = fixture.root.join("copies").join(label).join(leaf);
    copy_tree(source, &target);
    target
}

fn record_json(dir: &Path) -> Value {
    serde_json::from_slice(&fs::read(dir.join("record.json")).expect("record.json"))
        .expect("record JSON")
}

fn write_record_json(dir: &Path, value: &Value) {
    fs::write(
        dir.join("record.json"),
        serde_json::to_vec_pretty(value).expect("serialize record.json"),
    )
    .expect("write record.json");
}

fn tampered(
    fixture: &TaskFixture,
    source: &Path,
    label: &str,
    edit: impl FnOnce(&mut Value),
) -> PathBuf {
    let copy = copy_record(fixture, source, label);
    let mut value = record_json(&copy);
    edit(&mut value);
    write_record_json(&copy, &value);
    copy
}

/// Rewrites the stored task snapshot and keeps `taskSource.digest` consistent
/// so the request reaches the fixed-input checks instead of failing earlier.
fn retarget_snapshot_baseline(record_dir: &Path, commit: &str) {
    let snapshot = record_dir.join("task.json");
    let mut value: Value =
        serde_json::from_slice(&fs::read(&snapshot).expect("task.json")).expect("task JSON");
    value["baseline"]["commit"] = json!(commit);
    let bytes = serde_json::to_vec_pretty(&value).expect("serialize task.json");
    fs::write(&snapshot, &bytes).expect("write task.json");

    let mut record = record_json(record_dir);
    record["taskSource"]["digest"] = json!(digest::sha256_digest(&bytes));
    record["task"]["baselineCommit"] = json!(commit);
    write_record_json(record_dir, &record);
}

fn file_digests(dir: &Path) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir).expect("read record directory") {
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

fn image_with(repo_digest: &str, platform: &str) -> ImageInspect {
    ImageInspect {
        id: format!("sha256:{}", "8".repeat(64)),
        repo_digests: vec![repo_digest.to_string()],
        platform: platform.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Assertions
// ---------------------------------------------------------------------------

fn assert_written(outcome: &GradeOutcome) {
    assert_eq!(
        outcome.record.validate(),
        Ok(()),
        "record must satisfy the contract rules"
    );
    let stored = record::read_record(&outcome.record_dir).expect("record.json must be readable");
    assert_eq!(stored, outcome.record, "record.json must round-trip");
    assert_eq!(
        outcome
            .record_dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
        Some(outcome.record.record_id.clone()),
        "record directory leaf must equal recordId"
    );
}

fn stage_of(outcome: &GradeOutcome) -> (Option<Stage>, Option<ErrorCode>) {
    (
        outcome.record.stage,
        outcome.record.error.as_ref().and_then(|error| error.code),
    )
}

fn assert_regrade_input(outcome: &GradeOutcome, parent: &GradeOutcome, code: ErrorCode) {
    assert_written(outcome);
    assert_eq!(outcome.exit_code, 2, "regrade-input exits 2");
    assert_eq!(outcome.record.kind, RecordKind::Regrade);
    assert_eq!(outcome.record.outcome, Outcome::Error);
    assert_eq!(stage_of(outcome), (Some(Stage::RegradeInput), Some(code)));
    assert_eq!(
        outcome.record.parent_record_id.as_deref(),
        Some(parent.record.record_id.as_str())
    );
    assert_eq!(
        outcome.record.environment.container_id, None,
        "no container may exist for a regrade-input failure"
    );
    assert_eq!(outcome.record.cleanup, Cleanup::not_attempted());
    assert!(
        !outcome.record_dir.join("candidate.patch").exists(),
        "precheck failures must not copy candidate snapshots"
    );
}

fn assert_environment(outcome: &GradeOutcome, parent: &GradeOutcome, code: ErrorCode) {
    assert_written(outcome);
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(outcome.record.kind, RecordKind::Regrade);
    assert_eq!(outcome.record.outcome, Outcome::Error);
    assert_eq!(stage_of(outcome), (Some(Stage::Environment), Some(code)));
    assert_eq!(
        outcome.record.parent_record_id.as_deref(),
        Some(parent.record.record_id.as_str())
    );
    assert_eq!(outcome.record.environment.container_id, None);
    assert_eq!(outcome.record.cleanup, Cleanup::not_attempted());
}

/// The approved Schema rejects `candidate` objects that do not match their
/// `kind`, so the stored JSON must carry an explicit `null` instead.
fn assert_stored_json_has_null_candidate(outcome: &GradeOutcome) {
    let bytes = fs::read(outcome.record_dir.join("record.json")).expect("record.json");
    let stored: Value = serde_json::from_slice(&bytes).expect("record JSON");
    assert_eq!(
        stored["candidate"],
        Value::Null,
        "record.json must not carry candidate metadata the Schema rejects"
    );
    let record =
        rpatchtrial::record::GradeRecord::from_json_bytes(&bytes).expect("parse record.json");
    assert_eq!(record.validate(), Ok(()));
}

#[test]
fn lock_conflict_records_internal_with_the_parent_record() {
    let fixture = TaskFixture::new();
    let graded = grade_baseline(&fixture);
    fs::write(fixture.records_dir().join(".lock"), "pid=1\n").expect("lock file");

    let outcome = run_regrade(
        &regrade_request(&fixture, &graded.record_dir),
        &FakeRunner::ready(),
    );
    assert_written(&outcome);
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(outcome.record.kind, RecordKind::Regrade);
    assert_eq!(
        stage_of(&outcome),
        (Some(Stage::Internal), Some(ErrorCode::RecordLockConflict))
    );
    assert_eq!(
        outcome.record.parent_record_id.as_deref(),
        Some(graded.record.record_id.as_str()),
        "the canonical --record leaf names the parent"
    );
    assert!(outcome.record.task.is_none());
    assert!(outcome.record.candidate.is_none());
    assert!(outcome.record.checks.is_empty());
    assert_eq!(outcome.record.cleanup, Cleanup::not_attempted());
    assert_eq!(outcome.record.config.timeout_seconds, None);
    assert_eq!(outcome.record.environment.container_id, None);
}

#[test]
fn lock_conflict_without_a_usable_parent_still_writes_a_record() {
    let fixture = TaskFixture::new();
    let records = fixture.records_dir();
    fs::create_dir_all(&records).expect("records dir");
    fs::write(records.join(".lock"), "pid=1\n").expect("lock file");
    let missing = fixture.root.join("missing-record");

    let outcome = run_regrade(&regrade_request(&fixture, &missing), &FakeRunner::ready());
    assert_written(&outcome);
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(outcome.record.kind, RecordKind::Grade);
    assert_eq!(outcome.record.parent_record_id, None);
    assert_eq!(
        stage_of(&outcome),
        (Some(Stage::Internal), Some(ErrorCode::RecordLockConflict))
    );
    assert!(outcome.record.checks.is_empty());
}

// ---------------------------------------------------------------------------
// CLI usage
// ---------------------------------------------------------------------------

#[test]
fn missing_expectations_are_usage_errors_without_records() {
    let temp = tempfile::TempDir::new().expect("tempdir");
    let records = temp.path().join("records");
    let records_text = records.to_string_lossy().into_owned();

    let omitted = cli::run_args(
        [
            "rpatchtrial",
            "regrade",
            "--record",
            "runs/x",
            "--expect-image",
            "sha256:a",
            "--expect-tests",
            "sha256:b",
            "--records-dir",
            &records_text,
        ],
        &FakeRunner::ready(),
    );
    assert_eq!(omitted.exit_code, EXIT_USAGE, "omitted --expect-baseline");

    let empty = cli::run_args(
        [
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
            "--records-dir",
            &records_text,
        ],
        &FakeRunner::ready(),
    );
    assert_eq!(empty.exit_code, EXIT_USAGE, "empty --expect-baseline");

    let empty_record = cli::run_args(
        [
            "rpatchtrial",
            "regrade",
            "--record",
            "",
            "--expect-baseline",
            "sha256:a",
            "--expect-image",
            "sha256:b",
            "--expect-tests",
            "sha256:c",
            "--records-dir",
            &records_text,
        ],
        &FakeRunner::ready(),
    );
    assert_eq!(empty_record.exit_code, EXIT_USAGE, "empty --record");

    assert!(
        !records.exists(),
        "usage errors must not create the records directory"
    );
}

// ---------------------------------------------------------------------------
// Record identity and task anchors
// ---------------------------------------------------------------------------

#[test]
fn record_dir_leaf_must_match_record_id() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);
    let copy = copy_record(&fixture, &graded.record_dir, "leaf");
    let renamed = copy.with_file_name("20260101T000000Z-shipping-threshold-abcdef");
    fs::rename(&copy, &renamed).expect("rename record copy");

    let outcome = regrade(&fixture, &renamed);
    assert_regrade_input(&outcome, &graded, ErrorCode::RecordIdMismatch);
}

#[test]
fn empty_parent_record_id_is_never_copied_into_the_new_record() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);
    let copy = copy_record(&fixture, &graded.record_dir, "empty-id");
    let mut value = record_json(&copy);
    value["recordId"] = json!("");
    write_record_json(&copy, &value);

    let outcome = regrade(&fixture, &copy);
    assert_written(&outcome);
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(
        stage_of(&outcome),
        (Some(Stage::RegradeInput), Some(ErrorCode::RecordIdMismatch))
    );
    assert_eq!(
        outcome.record.parent_record_id, None,
        "an empty original recordId must not become an empty parentRecordId"
    );
    assert_eq!(outcome.record.validate(), Ok(()));
    let stored = record_json(&outcome.record_dir);
    assert_eq!(stored["parentRecordId"], Value::Null);
    assert_eq!(
        stored["kind"],
        json!("regrade"),
        "a regrade-input record may omit the parent"
    );
}

#[test]
fn unreadable_record_json_is_regrade_input_without_parent() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);
    let copy = copy_record(&fixture, &graded.record_dir, "unreadable");
    fs::write(copy.join("record.json"), b"{ not json").expect("corrupt record.json");

    let outcome = regrade(&fixture, &copy);
    assert_written(&outcome);
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(
        stage_of(&outcome),
        (Some(Stage::RegradeInput), Some(ErrorCode::RecordUnreadable))
    );
    assert!(outcome.record.parent_record_id.is_none());
    assert!(outcome.record.task.is_none());
    assert!(outcome.record.checks.is_empty());
    assert_eq!(outcome.record.cleanup, Cleanup::not_attempted());
}

#[test]
fn relative_missing_and_unresolved_task_sources_are_regrade_input() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);

    let relative_file = tampered(&fixture, &graded.record_dir, "relative-file", |value| {
        value["taskSource"]["file"] = json!("task.json");
    });
    assert_regrade_input(
        &regrade(&fixture, &relative_file),
        &graded,
        ErrorCode::TaskSourceMissing,
    );

    let relative_base = tampered(&fixture, &graded.record_dir, "relative-base", |value| {
        value["taskSource"]["baseDir"] = json!("grading");
    });
    assert_regrade_input(
        &regrade(&fixture, &relative_base),
        &graded,
        ErrorCode::TaskSourceMissing,
    );

    let missing_source = tampered(&fixture, &graded.record_dir, "missing-source", |value| {
        value["taskSource"] = Value::Null;
    });
    assert_regrade_input(
        &regrade(&fixture, &missing_source),
        &graded,
        ErrorCode::TaskSourceMissing,
    );

    let missing_digest = tampered(&fixture, &graded.record_dir, "missing-digest", |value| {
        value["taskSource"]["digest"] = Value::Null;
    });
    assert_regrade_input(
        &regrade(&fixture, &missing_digest),
        &graded,
        ErrorCode::TaskSourceMissing,
    );

    let missing_base = fixture.root.join("definitely-missing-rpatchtrial-dir");
    let missing_base_text = missing_base.to_string_lossy().into_owned();
    let unresolved = tampered(&fixture, &graded.record_dir, "missing-base", |value| {
        value["taskSource"]["baseDir"] = json!(missing_base_text);
    });
    assert_regrade_input(
        &regrade(&fixture, &unresolved),
        &graded,
        ErrorCode::PathUnresolved,
    );
}

#[test]
fn missing_or_tampered_task_snapshot_is_regrade_input() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);

    let missing = copy_record(&fixture, &graded.record_dir, "snapshot-missing");
    fs::remove_file(missing.join("task.json")).expect("remove task.json");
    assert_regrade_input(
        &regrade(&fixture, &missing),
        &graded,
        ErrorCode::SnapshotMissing,
    );

    let tampered_snapshot = copy_record(&fixture, &graded.record_dir, "snapshot-digest");
    let mut bytes = fs::read(tampered_snapshot.join("task.json")).expect("task.json");
    bytes.extend_from_slice(b"\n");
    fs::write(tampered_snapshot.join("task.json"), &bytes).expect("tamper task.json");
    assert_regrade_input(
        &regrade(&fixture, &tampered_snapshot),
        &graded,
        ErrorCode::SnapshotDigestMismatch,
    );
}

#[test]
fn six_field_snapshot_mismatch_is_regrade_input() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);

    let cases: [(&str, &str, Value); 3] = [
        ("task-version", "taskVersion", json!("9.9.9")),
        ("baseline", "baselineCommit", json!("0".repeat(40))),
        ("image-platform", "imagePlatform", json!("linux/arm64")),
    ];
    for (label, field, replacement) in cases {
        let copy = tampered(&fixture, &graded.record_dir, label, |value| {
            value["task"][field] = replacement.clone();
        });
        assert_regrade_input(
            &regrade(&fixture, &copy),
            &graded,
            ErrorCode::SnapshotMismatch,
        );
    }
}

#[test]
fn image_reference_is_not_part_of_the_six_field_identity() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);
    let copy = tampered(&fixture, &graded.record_dir, "image-reference", |value| {
        value["task"]["imageReference"] = json!("example.invalid/other:1");
    });

    let outcome = regrade(&fixture, &copy);
    assert_written(&outcome);
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.record.outcome, Outcome::Passed);
    assert_eq!(outcome.record.task, graded.record.task);
}

// ---------------------------------------------------------------------------
// Candidate snapshots
// ---------------------------------------------------------------------------

#[test]
fn candidate_size_and_digest_mismatches_are_regrade_input() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);

    let appended = copy_record(&fixture, &graded.record_dir, "candidate-appended");
    let mut bytes = fs::read(appended.join("candidate.patch")).expect("candidate.patch");
    bytes.extend_from_slice(b"# tampered\n");
    fs::write(appended.join("candidate.patch"), &bytes).expect("tamper candidate.patch");
    assert_regrade_input(
        &regrade(&fixture, &appended),
        &graded,
        ErrorCode::CandidateMismatch,
    );

    let wrong_size = tampered(&fixture, &graded.record_dir, "candidate-size", |value| {
        let bytes = value["candidate"]["bytes"]
            .as_u64()
            .expect("candidate bytes");
        value["candidate"]["bytes"] = json!(bytes + 1);
    });
    assert_regrade_input(
        &regrade(&fixture, &wrong_size),
        &graded,
        ErrorCode::CandidateMismatch,
    );

    let wrong_digest = tampered(&fixture, &graded.record_dir, "candidate-digest", |value| {
        value["candidate"]["sha256"] = json!(common::digest('d'));
    });
    assert_regrade_input(
        &regrade(&fixture, &wrong_digest),
        &graded,
        ErrorCode::CandidateMismatch,
    );
}

#[test]
fn missing_candidate_snapshots_are_regrade_input() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);

    let missing_file = copy_record(&fixture, &graded.record_dir, "candidate-missing");
    fs::remove_file(missing_file.join("candidate.patch")).expect("remove candidate.patch");
    assert_regrade_input(
        &regrade(&fixture, &missing_file),
        &graded,
        ErrorCode::CandidateMissing,
    );

    let null_candidate = tampered(&fixture, &graded.record_dir, "candidate-null", |value| {
        value["candidate"] = Value::Null;
        value["artifacts"]["patch"] = Value::Null;
    });
    assert_regrade_input(
        &regrade(&fixture, &null_candidate),
        &graded,
        ErrorCode::CandidateMissing,
    );

    let no_artifact = tampered(
        &fixture,
        &graded.record_dir,
        "candidate-artifact",
        |value| {
            value["artifacts"]["patch"] = Value::Null;
        },
    );
    assert_regrade_input(
        &regrade(&fixture, &no_artifact),
        &graded,
        ErrorCode::CandidateMissing,
    );
}

#[test]
fn corrupt_parent_metadata_is_not_copied_into_regrade_input_records() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);
    let loaded = task::load_task(&fixture.task_file).expect("valid task");

    let null_candidate = tampered(&fixture, &graded.record_dir, "null-candidate", |value| {
        value["candidate"]["fileName"] = Value::Null;
        value["candidate"]["sha256"] = Value::Null;
        value["candidate"]["bytes"] = Value::Null;
    });
    let outcome = regrade(&fixture, &null_candidate);
    assert_regrade_input(&outcome, &graded, ErrorCode::CandidateMissing);
    assert!(
        outcome.record.candidate.is_none(),
        "a candidate the schema rejects must not be copied into the new record"
    );
    assert_eq!(
        outcome.record.validate_against_task(&loaded.task),
        Ok(()),
        "the rejected record still describes the task it was anchored to"
    );
    assert_stored_json_has_null_candidate(&outcome);

    let empty_file_name = tampered(&fixture, &graded.record_dir, "empty-file-name", |value| {
        value["candidate"]["fileName"] = json!("");
    });
    let outcome = regrade(&fixture, &empty_file_name);
    assert_regrade_input(&outcome, &graded, ErrorCode::CandidateMissing);
    assert_stored_json_has_null_candidate(&outcome);

    let baseline = grade_baseline(&fixture);
    let dirty_baseline = tampered(&fixture, &baseline.record_dir, "dirty-baseline", |value| {
        value["candidate"]["bytes"] = json!(12);
    });
    let outcome = regrade(&fixture, &dirty_baseline);
    assert_regrade_input(&outcome, &baseline, ErrorCode::CandidateMismatch);
    assert_stored_json_has_null_candidate(&outcome);

    let bad_source_digest = tampered(&fixture, &graded.record_dir, "bad-source", |value| {
        value["taskSource"]["digest"] = json!("sha256:not-a-digest");
    });
    let outcome = regrade(&fixture, &bad_source_digest);
    assert_regrade_input(&outcome, &graded, ErrorCode::SnapshotDigestMismatch);
    assert_eq!(
        outcome
            .record
            .task_source
            .as_ref()
            .and_then(|source| source.digest.as_deref()),
        None,
        "an unusable taskSource digest must not be copied verbatim"
    );

    let mismatched_snapshot = tampered(&fixture, &graded.record_dir, "bad-task", |value| {
        value["task"]["taskId"] = json!("other-task");
    });
    let outcome = regrade(&fixture, &mismatched_snapshot);
    assert_regrade_input(&outcome, &graded, ErrorCode::SnapshotMismatch);
    assert!(
        outcome.record.task.is_none(),
        "an unverified task block must not be copied"
    );
}

#[test]
fn baseline_candidate_must_not_carry_a_patch() {
    let fixture = TaskFixture::new();
    let graded = grade_baseline(&fixture);
    assert_eq!(
        graded
            .record
            .candidate
            .as_ref()
            .map(|candidate| candidate.kind),
        Some(rpatchtrial::record::CandidateKind::Baseline)
    );

    let with_file = copy_record(&fixture, &graded.record_dir, "baseline-with-file");
    fs::write(with_file.join("candidate.patch"), APPLICABLE_PATCH).expect("add patch file");
    assert_regrade_input(
        &regrade(&fixture, &with_file),
        &graded,
        ErrorCode::CandidateMismatch,
    );

    let with_artifact = tampered(&fixture, &graded.record_dir, "baseline-artifact", |value| {
        value["artifacts"]["patch"] = json!("candidate.patch");
    });
    assert_regrade_input(
        &regrade(&fixture, &with_artifact),
        &graded,
        ErrorCode::CandidateMismatch,
    );

    let baseline = regrade(&fixture, &graded.record_dir);
    assert_written(&baseline);
    assert_eq!(baseline.exit_code, 0);
    assert_eq!(baseline.record.outcome, Outcome::Passed);
    assert!(baseline.record.artifacts.patch.is_none());
}

// ---------------------------------------------------------------------------
// Operator expectations
// ---------------------------------------------------------------------------

#[test]
fn expectation_mismatches_are_regrade_input() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);

    let mut wrong_baseline = regrade_request(&fixture, &graded.record_dir);
    wrong_baseline.expect_baseline = "0".repeat(40);
    assert_regrade_input(
        &run_regrade(&wrong_baseline, &runner(&fixture)),
        &graded,
        ErrorCode::ExpectationMismatch,
    );

    let mut wrong_image = regrade_request(&fixture, &graded.record_dir);
    wrong_image.expect_image = common::digest('5');
    assert_regrade_input(
        &run_regrade(&wrong_image, &runner(&fixture)),
        &graded,
        ErrorCode::ExpectationMismatch,
    );

    let mut wrong_tests = regrade_request(&fixture, &graded.record_dir);
    wrong_tests.expect_tests = common::digest('6');
    assert_regrade_input(
        &run_regrade(&wrong_tests, &runner(&fixture)),
        &graded,
        ErrorCode::ExpectationMismatch,
    );
}

// ---------------------------------------------------------------------------
// Fixed inputs
// ---------------------------------------------------------------------------

#[test]
fn missing_baseline_is_regrade_input() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);
    let copy = copy_record(&fixture, &graded.record_dir, "baseline-missing");
    let missing_commit = "0".repeat(40);
    retarget_snapshot_baseline(&copy, &missing_commit);

    let mut request = regrade_request(&fixture, &copy);
    request.expect_baseline = missing_commit;
    assert_regrade_input(
        &run_regrade(&request, &runner(&fixture)),
        &graded,
        ErrorCode::BaselineMissing,
    );
}

#[test]
fn unreachable_baseline_is_regrade_input() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);
    let copy = copy_record(&fixture, &graded.record_dir, "baseline-unreachable");

    let orphan = commit_file(&fixture.repo, "orphan.txt", "orphan\n", "orphan commit");
    git(
        &fixture.repo,
        &["checkout", "-q", "--detach", &fixture.commit],
    );
    git(&fixture.repo, &["branch", "-q", "-D", "main"]);
    let exists = git(
        &fixture.repo,
        &["cat-file", "-e", &format!("{orphan}^{{commit}}")],
    );
    assert!(exists.is_empty());

    retarget_snapshot_baseline(&copy, &orphan);
    let mut request = regrade_request(&fixture, &copy);
    request.expect_baseline = orphan;
    assert_regrade_input(
        &run_regrade(&request, &runner(&fixture)),
        &graded,
        ErrorCode::BaselineUnreachable,
    );
}

#[test]
fn image_and_materials_problems_are_regrade_input() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);

    let no_image = FakeRunner {
        image: None,
        ..runner(&fixture)
    };
    assert_regrade_input(
        &run_regrade(&regrade_request(&fixture, &graded.record_dir), &no_image),
        &graded,
        ErrorCode::ImageMissing,
    );

    let other_digest = FakeRunner {
        image: Some(image_with(
            &format!("rust@{}", common::digest('5')),
            PLATFORM_LINUX_AMD64,
        )),
        ..runner(&fixture)
    };
    assert_regrade_input(
        &run_regrade(
            &regrade_request(&fixture, &graded.record_dir),
            &other_digest,
        ),
        &graded,
        ErrorCode::ImageMissing,
    );

    let wrong_platform = FakeRunner {
        image: Some(image_with(
            &format!("rust@{}", fixture.image_digest),
            "linux/arm64",
        )),
        ..runner(&fixture)
    };
    assert_regrade_input(
        &run_regrade(
            &regrade_request(&fixture, &graded.record_dir),
            &wrong_platform,
        ),
        &graded,
        ErrorCode::ImagePlatformMismatch,
    );

    let request = regrade_request(&fixture, &graded.record_dir);
    fs::remove_dir_all(&fixture.materials).expect("remove materials");
    assert_regrade_input(
        &run_regrade(&request, &runner(&fixture)),
        &graded,
        ErrorCode::TestsDigestMismatch,
    );
}

#[test]
fn regrade_copies_the_verified_snapshot_candidate_and_materials() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);
    let parent_snapshot = fs::read(graded.record_dir.join("task.json")).expect("parent snapshot");
    let parent_patch = graded.record_dir.join("candidate.patch");
    let material = fixture.materials.join("run_checks.py");
    let material_bytes = fs::read(&material).expect("material bytes");

    let runner = runner(&fixture);
    let outcome = run_regrade(&regrade_request(&fixture, &graded.record_dir), &runner);
    assert_written(&outcome);
    assert_eq!(outcome.record.outcome, Outcome::Passed);
    assert_eq!(
        fs::read(outcome.record_dir.join("task.json")).expect("new snapshot"),
        parent_snapshot,
        "the digest-checked task.json bytes are the bytes written to the new record"
    );

    let copies = runner.copied_inputs();
    let patch_copy = copies
        .iter()
        .find(|copy| copy.dest == "/inputs/candidate.patch")
        .expect("the candidate patch must be copied");
    assert_ne!(
        patch_copy.host, parent_patch,
        "the container must copy the staged candidate, not the saved record"
    );
    assert_eq!(
        patch_copy.bytes.as_deref(),
        Some(APPLICABLE_PATCH.as_bytes())
    );
    assert_eq!(
        patch_copy
            .bytes
            .as_deref()
            .map(digest::sha256_digest)
            .as_deref(),
        outcome
            .record
            .candidate
            .as_ref()
            .and_then(|candidate| candidate.sha256.as_deref()),
        "the copied patch must match the saved size/sha verification"
    );

    let material_copy = copies
        .iter()
        .find(|copy| copy.dest == "/grading/run_checks.py")
        .expect("the grading materials must be copied");
    assert_ne!(
        material_copy.host, material,
        "the container must copy the staged materials"
    );
    assert_eq!(
        material_copy.bytes.as_deref(),
        Some(material_bytes.as_slice())
    );
}

#[test]
fn tampered_materials_are_regrade_input() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);
    let request = regrade_request(&fixture, &graded.record_dir);
    fs::write(fixture.materials.join("extra.py"), "print('extra')\n").expect("add material");

    assert_regrade_input(
        &run_regrade(&request, &runner(&fixture)),
        &graded,
        ErrorCode::TestsDigestMismatch,
    );
}

#[derive(Debug)]
struct NoDocker;

fn docker_missing() -> CommandFailure {
    CommandFailure::Missing("docker".to_string())
}

impl ContainerRunner for NoDocker {
    fn inspect_image(&self, _reference: &str) -> std::result::Result<ImageInspect, CommandFailure> {
        Err(docker_missing())
    }

    fn start(&self, _spec: &ContainerSpec) -> std::result::Result<ContainerId, CommandFailure> {
        Err(docker_missing())
    }

    fn probe_workspace(
        &self,
        _container: &ContainerId,
    ) -> std::result::Result<ProbeReport, CommandFailure> {
        Err(docker_missing())
    }

    fn materials_write_denied(
        &self,
        _container: &ContainerId,
        _root: &str,
    ) -> std::result::Result<bool, CommandFailure> {
        Err(docker_missing())
    }

    fn copy_in(
        &self,
        _container: &ContainerId,
        _host: &Path,
        _dest: &str,
    ) -> std::result::Result<(), CommandFailure> {
        Err(docker_missing())
    }

    fn exec(
        &self,
        _container: &ContainerId,
        _command: &[String],
        _timeout: Duration,
    ) -> std::result::Result<ExecOutput, CommandFailure> {
        Err(docker_missing())
    }

    fn exec_as_root(
        &self,
        _container: &ContainerId,
        _command: &[String],
        _timeout: Duration,
    ) -> std::result::Result<ExecOutput, CommandFailure> {
        Err(docker_missing())
    }

    fn read_file(
        &self,
        _container: &ContainerId,
        _path: &str,
    ) -> std::result::Result<Vec<u8>, CommandFailure> {
        Err(docker_missing())
    }

    fn remove(&self, _container: &ContainerId) -> std::result::Result<(), CommandFailure> {
        Err(docker_missing())
    }
}

#[test]
fn unavailable_docker_is_an_environment_error() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);

    let outcome = run_regrade(&regrade_request(&fixture, &graded.record_dir), &NoDocker);
    assert_environment(&outcome, &graded, ErrorCode::DockerUnavailable);
    assert!(outcome.record.task.is_some());
    assert!(
        !outcome.record.checks.is_empty()
            && outcome.record.checks.iter().all(|check| !check.executed),
        "parsed snapshots keep unexecuted checks"
    );
}

// ---------------------------------------------------------------------------
// Parent-record constraints and repeated regrades
// ---------------------------------------------------------------------------

#[test]
fn parent_record_id_constraints_are_enforced() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);
    assert!(
        graded.record.parent_record_id.is_none(),
        "grade has no parent"
    );

    let empty_parent = tampered(&fixture, &graded.record_dir, "empty-parent", |value| {
        value["kind"] = json!("regrade");
        value["parentRecordId"] = json!("");
    });
    let outcome = regrade(&fixture, &empty_parent);
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (Some(Stage::RegradeInput), Some(ErrorCode::RecordUnreadable))
    );

    let grade_with_parent = tampered(&fixture, &graded.record_dir, "grade-parent", |value| {
        value["parentRecordId"] = json!("20260101T000000Z-shipping-threshold-abcdef");
    });
    let outcome = regrade(&fixture, &grade_with_parent);
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (Some(Stage::RegradeInput), Some(ErrorCode::RecordUnreadable))
    );

    let regrade_without_parent = tampered(
        &fixture,
        &graded.record_dir,
        "regrade-parent-missing",
        |value| {
            value["kind"] = json!("regrade");
        },
    );
    let outcome = regrade(&fixture, &regrade_without_parent);
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (Some(Stage::RegradeInput), Some(ErrorCode::RecordUnreadable))
    );
}

#[test]
fn artifacts_dir_dot_path_supports_normal_and_repeated_regrades() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);
    assert_eq!(graded.record.artifacts.dir, ".");
    let records_dir = fixture.records_dir();

    let original = records_dir.join(&graded.record.record_id);
    assert_eq!(original, graded.record_dir);
    let original_hashes = file_digests(&original);

    let first = regrade(&fixture, &original);
    assert_written(&first);
    assert_eq!(first.exit_code, 0);
    assert_eq!(first.record.outcome, Outcome::Passed);
    assert_eq!(first.record.artifacts.dir, ".");
    assert_eq!(
        first.record.parent_record_id.as_deref(),
        Some(graded.record.record_id.as_str())
    );
    assert_eq!(first.record.checks, graded.record.checks);
    assert_ne!(first.record.record_id, graded.record.record_id);

    let first_dir = records_dir.join(&first.record.record_id);
    assert_eq!(first_dir, first.record_dir);
    assert_eq!(
        fs::read(first_dir.join("task.json")).expect("task snapshot"),
        fs::read(original.join("task.json")).expect("original task snapshot")
    );
    assert_eq!(
        fs::read(first_dir.join("candidate.patch")).expect("candidate snapshot"),
        fs::read(original.join("candidate.patch")).expect("original candidate snapshot")
    );

    let first_hashes = file_digests(&first_dir);
    let second = regrade(&fixture, &first_dir);
    assert_written(&second);
    assert_eq!(second.exit_code, 0);
    assert_eq!(second.record.artifacts.dir, ".");
    assert_eq!(
        second.record.parent_record_id.as_deref(),
        Some(first.record.record_id.as_str()),
        "a regrade record can itself be regraded"
    );
    assert_eq!(second.record.checks, first.record.checks);
    assert_eq!(
        records_dir.join(&second.record.record_id),
        second.record_dir
    );

    assert_eq!(
        file_digests(&original),
        original_hashes,
        "regrading must not modify the original record"
    );
    assert_eq!(
        file_digests(&first_dir),
        first_hashes,
        "re-regrading a regrade record must not modify it"
    );
}

#[test]
fn regrade_timeout_override_is_recorded() {
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);
    let mut request = regrade_request(&fixture, &graded.record_dir);
    request.timeout_seconds = Some(42);

    let outcome = run_regrade(&request, &runner(&fixture));
    assert_written(&outcome);
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.record.config.timeout_seconds, Some(42));
}

#[test]
fn imported_parent_ids_are_carried_into_a_successful_regrade() {
    // The approved Schema only requires `recordId`/`parentRecordId` to be
    // non-empty, so a Schema-valid record whose id is not the generated
    // timestamp form must still keep its parent on a successful regrade.
    let fixture = TaskFixture::new();
    let graded = grade_patch(&fixture);
    let source = copy_record(&fixture, &graded.record_dir, "imported-source");
    let copy = fixture
        .root
        .join("copies")
        .join("imported")
        .join("imported-grade");
    copy_tree(&source, &copy);
    let mut value = record_json(&copy);
    value["recordId"] = json!("imported-grade");
    write_record_json(&copy, &value);

    let outcome = regrade(&fixture, &copy);
    assert_written(&outcome);
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.record.outcome, Outcome::Passed);
    assert_eq!(
        outcome.record.parent_record_id.as_deref(),
        Some("imported-grade"),
        "a non-empty imported id must be recorded as the parent"
    );
    assert_eq!(outcome.record.validate(), Ok(()));
    let stored = record_json(&outcome.record_dir);
    assert_eq!(stored["parentRecordId"], json!("imported-grade"));
    assert_eq!(stored["kind"], json!("regrade"));
}

// T034/T035: the run-record regradable facts live in their own module so the
// documented `cargo test --test regrade_flow` covers them.
#[path = "common/run_regrade.rs"]
mod run_regrade;
