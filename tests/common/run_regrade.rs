use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rpatchtrial::digest::{materials_digest, sha256_digest};
use rpatchtrial::error::{ErrorCode, Stage};
use rpatchtrial::record::{
    Artifacts, Candidate, Cleanup, Config, EnvironmentFacts, GradeRecord, Outcome, RecordError,
    RecordKind, TaskSnapshot, TaskSource, Timing,
};
use rpatchtrial::run_record::{evaluate_regradable, RegradableReason};
use rpatchtrial::task::{parse_task, CheckKind};
use serde_json::json;
use tempfile::TempDir;

const CREATED: &str = "2026-11-27T02:00:00Z";
const RECORD_ID: &str = "20261127T020001Z-shipping-threshold-abcdef";
const PATCH: &[u8] = b"diff --git a/shipping.py b/shipping.py\n";

fn write_task(root: &Path) -> (Vec<u8>, String) {
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    assert!(Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    let materials = root.join("materials");
    fs::create_dir_all(&materials).unwrap();
    fs::write(materials.join("run_checks.py"), "print('ok')\n").unwrap();
    fs::write(root.join("problem.md"), "Fix shipping.\n").unwrap();
    let tests_digest = materials_digest(&materials).unwrap();
    let value = json!({
        "schemaVersion": 1,
        "taskId": "shipping-threshold",
        "taskVersion": "1.0.0",
        "problemStatement": root.join("problem.md").to_string_lossy(),
        "baseline": {
            "repository": repo.to_string_lossy(),
            "commit": "c1ee7f8237998c7008d629ca991e26b7b22b71b5"
        },
        "image": {
            "reference": "rust:1.91.1",
            "digest": format!("sha256:{}", "8".repeat(64)),
            "platform": "linux/amd64"
        },
        "grading": {
            "materialsDir": materials.to_string_lossy(),
            "testsDigest": tests_digest,
            "entrypoint": ["python3", "/grading/run_checks.py", "{results}"],
            "resultsPath": "/workspace/results.jsonl",
            "workspace": "/workspace",
            "worktree": "/workspace/repo"
        },
        "expectedChecks": [{"id": "goal-5000", "kind": "goal", "description": "goal"}],
        "allowedPaths": ["shipping.py"],
        "timeouts": {"gradingSeconds": 120},
        "budgets": {"agentWallClockSeconds": 60, "maxModelRequests": 10}
    });
    let bytes = serde_json::to_vec_pretty(&value).unwrap();
    fs::write(root.join("task.json"), &bytes).unwrap();
    (bytes, tests_digest)
}

fn record(root: &Path, task_bytes: &[u8]) -> GradeRecord {
    let task = parse_task(task_bytes).unwrap();
    let snapshot = TaskSnapshot::from_task(&task);
    let record_id = RECORD_ID.to_string();
    let dir = root.join(&record_id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("task.json"), task_bytes).unwrap();
    fs::write(dir.join("candidate.patch"), PATCH).unwrap();
    GradeRecord {
        schema_version: 1,
        record_id,
        kind: RecordKind::Grade,
        created_at: CREATED.to_string(),
        task_source: Some(TaskSource {
            file: root.join("task.json").to_string_lossy().into_owned(),
            base_dir: root.to_string_lossy().into_owned(),
            digest: Some(sha256_digest(task_bytes)),
        }),
        task: Some(snapshot),
        candidate: Some(Candidate::patch(
            "candidate.patch",
            sha256_digest(PATCH),
            PATCH.len() as u64,
        )),
        outcome: Outcome::Error,
        stage: Some(Stage::Internal),
        checks: vec![rpatchtrial::record::CheckResult::not_executed(
            "goal-5000",
            CheckKind::Goal,
        )],
        error: Some(RecordError {
            stage: Stage::Internal,
            code: Some(ErrorCode::Internal),
            message: "fixture".to_string(),
        }),
        timing: Timing::between(CREATED, CREATED, 0),
        environment: EnvironmentFacts::host_only(),
        config: Config::seconds(120),
        cleanup: Cleanup::not_attempted(),
        artifacts: Artifacts {
            patch: Some("candidate.patch".to_string()),
            ..Artifacts::at(".")
        },
        warnings: Vec::new(),
        parent_record_id: None,
    }
}

fn write(dir: &Path, record: &GradeRecord) {
    rpatchtrial::record::write_record(dir, record).unwrap();
}

#[test]
fn a_complete_grade_record_is_regradable() {
    let temp = TempDir::new().unwrap();
    let (bytes, _tests) = write_task(temp.path());
    let mut record = record(temp.path(), &bytes);
    record.stage = Some(Stage::Internal);
    record.error = Some(RecordError {
        stage: Stage::Internal,
        code: Some(ErrorCode::Internal),
        message: "not a lock".to_string(),
    });
    let dir = temp.path().join(RECORD_ID);
    write(&dir, &record);
    assert_eq!(evaluate_regradable(&dir), (true, None));
}

#[test]
fn every_precondition_reports_its_own_first_failure() {
    let temp = TempDir::new().unwrap();
    let (bytes, _tests) = write_task(temp.path());
    let record = record(temp.path(), &bytes);
    let dir = temp.path().join(RECORD_ID);

    let missing = temp.path().join("missing");
    assert_eq!(
        evaluate_regradable(&missing),
        (false, Some(RegradableReason::RecordMissing))
    );

    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("record.json"), b"not json").unwrap();
    assert_eq!(
        evaluate_regradable(&dir),
        (false, Some(RegradableReason::RecordUnreadable))
    );

    let mut lock = record.clone();
    lock.stage = Some(Stage::Internal);
    lock.error = Some(RecordError {
        stage: Stage::Internal,
        code: Some(ErrorCode::RecordLockConflict),
        message: "locked".to_string(),
    });
    write(&dir, &lock);
    assert_eq!(
        evaluate_regradable(&dir),
        (false, Some(RegradableReason::RecordLockConflict))
    );

    write(&dir, &record);
    fs::remove_file(dir.join("task.json")).unwrap();
    assert_eq!(
        evaluate_regradable(&dir),
        (false, Some(RegradableReason::SnapshotMissing))
    );

    fs::write(dir.join("task.json"), b"changed").unwrap();
    assert_eq!(
        evaluate_regradable(&dir),
        (false, Some(RegradableReason::SnapshotDigestMismatch))
    );

    fs::write(dir.join("task.json"), &bytes).unwrap();
    let mut mismatch = record.clone();
    mismatch.task.as_mut().unwrap().baseline_commit = "d".repeat(40);
    write(&dir, &mismatch);
    assert_eq!(
        evaluate_regradable(&dir),
        (false, Some(RegradableReason::SnapshotMismatch))
    );

    write(&dir, &record);
    let mut id = record.clone();
    id.record_id = "20261127T020001Z-shipping-threshold-xxxxxx".to_string();
    write(&dir, &id);
    assert_eq!(
        evaluate_regradable(&dir),
        (false, Some(RegradableReason::RecordIdMismatch))
    );

    write(&dir, &record);
    fs::remove_file(dir.join("candidate.patch")).unwrap();
    assert_eq!(
        evaluate_regradable(&dir),
        (false, Some(RegradableReason::CandidateMissing))
    );

    fs::write(dir.join("candidate.patch"), b"tampered").unwrap();
    assert_eq!(
        evaluate_regradable(&dir),
        (false, Some(RegradableReason::CandidateMismatch))
    );

    fs::write(dir.join("candidate.patch"), PATCH).unwrap();
    let mut no_source = record.clone();
    no_source.task_source = None;
    write(&dir, &no_source);
    assert_eq!(
        evaluate_regradable(&dir),
        (false, Some(RegradableReason::TaskSourceMissing))
    );
}

#[test]
fn a_baseline_candidate_is_not_regradable() {
    let temp = TempDir::new().unwrap();
    let (bytes, _tests) = write_task(temp.path());
    let mut record = record(temp.path(), &bytes);
    record.candidate = Some(Candidate::baseline());
    record.artifacts.patch = None;
    let dir = temp.path().join(RECORD_ID);
    write(&dir, &record);
    assert_eq!(
        evaluate_regradable(&dir),
        (false, Some(RegradableReason::CandidateMissing))
    );
}

#[test]
fn the_run_record_can_verify_the_same_anchored_directory() {
    // The run-level verify_dir reuses the same facts; a fully written run
    // directory is covered by the run_flow tests. Here the grade record's own
    // validation confirms the fixture paths are realistic.
    let temp = TempDir::new().unwrap();
    let (bytes, _tests) = write_task(temp.path());
    let record = record(temp.path(), &bytes);
    let dir = temp.path().join(RECORD_ID);
    write(&dir, &record);
    record
        .verify_dir(&dir)
        .expect("fixture directory is consistent");
    let _ = PathBuf::from(&dir);
}
