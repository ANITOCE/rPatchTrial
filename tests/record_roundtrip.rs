//! T008: grade-record shape, stage/outcome combinations, cross-field rules and
//! record-directory round-trip.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use rpatchtrial::error::{ErrorCode, Stage};
use rpatchtrial::record::{
    self, rules, Artifacts, Candidate, CandidateKind, CheckResult, CheckStatus, Cleanup, Config,
    EnvironmentFacts, GradeRecord, Outcome, RecordError, RecordKind, TaskSnapshot, TaskSource,
    Timing,
};
use rpatchtrial::task::{
    Baseline, Budgets, CheckKind, ExpectedCheck, GradingSpec, ImageSpec, TaskRecord, Timeouts,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const TS: &str = "2026-11-25T01:02:03Z";
const FINISH: &str = "2026-11-25T01:02:05Z";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const RECORD_ID: &str = "20261125T010203Z-shipping-threshold-a1b2c3";

fn digest(hex_char: char) -> String {
    format!("sha256:{}", hex_char.to_string().repeat(64))
}

fn abs(name: &str) -> String {
    std::env::temp_dir()
        .join(name)
        .to_string_lossy()
        .into_owned()
}

fn sample_task() -> TaskRecord {
    TaskRecord {
        schema_version: 1,
        task_id: "shipping-threshold".to_string(),
        task_version: "1.0.0".to_string(),
        problem_statement: "problem.md".to_string(),
        baseline: Baseline {
            repository: "repo-src".to_string(),
            commit: COMMIT.to_string(),
        },
        image: ImageSpec {
            reference: "rust:1.91.1".to_string(),
            digest: digest('a'),
            platform: "linux/amd64".to_string(),
        },
        grading: GradingSpec {
            materials_dir: "grading".to_string(),
            tests_digest: digest('b'),
            entrypoint: vec![
                "python3".to_string(),
                "/grading/run_checks.py".to_string(),
                "{results}".to_string(),
            ],
            results_path: "/workspace/results.jsonl".to_string(),
            workspace: "/workspace".to_string(),
            worktree: "/workspace/repo".to_string(),
        },
        expected_checks: vec![
            ExpectedCheck {
                id: "goal-5000".to_string(),
                kind: CheckKind::Goal,
                description: "fee at 5000".to_string(),
            },
            ExpectedCheck {
                id: "regression-4999".to_string(),
                kind: CheckKind::Regression,
                description: "fee at 4999".to_string(),
            },
            ExpectedCheck {
                id: "regression-5001".to_string(),
                kind: CheckKind::Regression,
                description: "fee at 5001".to_string(),
            },
        ],
        allowed_paths: vec!["src/shipping.py".to_string()],
        timeouts: Timeouts {
            grading_seconds: 600,
        },
        budgets: Budgets {
            agent_wall_clock_seconds: 900,
            max_model_requests: 40,
        },
    }
}

fn snapshot() -> TaskSnapshot {
    TaskSnapshot::from_task(&sample_task())
}

fn container_environment() -> EnvironmentFacts {
    EnvironmentFacts {
        host_os: "windows".to_string(),
        docker_context: Some("desktop-linux".to_string()),
        docker_server_version: Some("29.1.2".to_string()),
        image_id: Some(digest('e')),
        image_platform: Some("linux/amd64".to_string()),
        baseline_sha: Some(COMMIT.to_string()),
        container_id: Some("0123456789ab".to_string()),
    }
}

fn executed_checks(statuses: &[CheckStatus]) -> Vec<CheckResult> {
    sample_task()
        .expected_checks
        .iter()
        .zip(statuses)
        .map(|(expected, status)| {
            CheckResult::executed(expected.id.clone(), expected.kind, *status)
        })
        .collect()
}

fn unexecuted_checks() -> Vec<CheckResult> {
    sample_task()
        .expected_checks
        .iter()
        .map(|expected| CheckResult::not_executed(expected.id.clone(), expected.kind))
        .collect()
}

fn passed_record() -> GradeRecord {
    GradeRecord {
        schema_version: 1,
        record_id: RECORD_ID.to_string(),
        kind: RecordKind::Grade,
        created_at: TS.to_string(),
        task_source: Some(TaskSource {
            file: abs("task.json"),
            base_dir: abs("base"),
            digest: Some(digest('f')),
        }),
        task: Some(snapshot()),
        candidate: Some(Candidate::baseline()),
        outcome: Outcome::Passed,
        stage: None,
        checks: executed_checks(&[CheckStatus::Pass, CheckStatus::Pass, CheckStatus::Pass]),
        error: None,
        timing: Timing::between(TS, FINISH, 2000),
        environment: container_environment(),
        config: Config::seconds(600),
        cleanup: Cleanup::removed(),
        artifacts: Artifacts::at("."),
        warnings: Vec::new(),
        parent_record_id: None,
    }
}

fn failed_record() -> GradeRecord {
    let mut record = passed_record();
    record.outcome = Outcome::Failed;
    record.checks = executed_checks(&[CheckStatus::Pass, CheckStatus::Pass, CheckStatus::Fail]);
    record
}

fn patch_scope_record() -> GradeRecord {
    let mut record = passed_record();
    record.outcome = Outcome::Failed;
    record.stage = Some(Stage::PatchScope);
    record.candidate = Some(Candidate::patch("candidate.patch", digest('d'), 64));
    record.checks = unexecuted_checks();
    record.error = Some(RecordError {
        stage: Stage::PatchScope,
        code: Some(ErrorCode::PathNotAllowed),
        message: "tests/test_shipping.py is outside allowedPaths".to_string(),
    });
    record.environment = EnvironmentFacts::host_only();
    record.cleanup = Cleanup::not_attempted();
    record
}

fn patch_apply_record() -> GradeRecord {
    let mut record = passed_record();
    record.outcome = Outcome::Failed;
    record.stage = Some(Stage::PatchApply);
    record.candidate = Some(Candidate::patch("candidate.patch", digest('d'), 64));
    record.checks = unexecuted_checks();
    record.error = Some(RecordError {
        stage: Stage::PatchApply,
        code: Some(ErrorCode::PatchApplyFailed),
        message: "git apply rejected the patch".to_string(),
    });
    record
}

fn environment_error_record() -> GradeRecord {
    let mut record = passed_record();
    record.outcome = Outcome::Error;
    record.stage = Some(Stage::Environment);
    record.checks = unexecuted_checks();
    record.error = Some(RecordError {
        stage: Stage::Environment,
        code: Some(ErrorCode::ReadinessTimeout),
        message: "workspace was not ready within 10s".to_string(),
    });
    record
}

fn task_input_record() -> GradeRecord {
    GradeRecord {
        schema_version: 1,
        record_id: RECORD_ID.to_string(),
        kind: RecordKind::Grade,
        created_at: TS.to_string(),
        task_source: None,
        task: None,
        candidate: None,
        outcome: Outcome::Error,
        stage: Some(Stage::TaskInput),
        checks: Vec::new(),
        error: Some(RecordError {
            stage: Stage::TaskInput,
            code: Some(ErrorCode::TaskParse),
            message: "task.json is not valid JSON".to_string(),
        }),
        timing: Timing::between(TS, FINISH, 2000),
        environment: EnvironmentFacts::host_only(),
        config: Config::unresolved(),
        cleanup: Cleanup::not_attempted(),
        artifacts: Artifacts::at("."),
        warnings: Vec::new(),
        parent_record_id: None,
    }
}

fn regrade_input_record() -> GradeRecord {
    let mut record = task_input_record();
    record.kind = RecordKind::Regrade;
    record.stage = Some(Stage::RegradeInput);
    record.error = Some(RecordError {
        stage: Stage::RegradeInput,
        code: Some(ErrorCode::RecordUnreadable),
        message: "record.json is missing".to_string(),
    });
    record
}

fn grading_incomplete_record() -> GradeRecord {
    let mut record = passed_record();
    record.outcome = Outcome::Error;
    record.stage = Some(Stage::GradingIncomplete);
    record.error = Some(RecordError {
        stage: Stage::GradingIncomplete,
        code: Some(ErrorCode::DuplicateCheck),
        message: "results contained a duplicate check id".to_string(),
    });
    record
}

fn entrypoint_nonzero_record() -> GradeRecord {
    let mut record = passed_record();
    record.outcome = Outcome::Error;
    record.stage = Some(Stage::GradingIncomplete);
    record.checks = Vec::new();
    record.error = Some(RecordError {
        stage: Stage::GradingIncomplete,
        code: Some(ErrorCode::EntrypointNonzero),
        message: "grading entrypoint exited 7".to_string(),
    });
    record
}

fn regrade_record() -> GradeRecord {
    let mut record = passed_record();
    record.kind = RecordKind::Regrade;
    record.parent_record_id = Some(RECORD_ID.to_string());
    record
}

fn rule_of(record: &GradeRecord) -> Option<&'static str> {
    record.validate().err().map(|violation| violation.rule)
}

fn task_rule_of(record: &GradeRecord, task: &TaskRecord) -> Option<&'static str> {
    record
        .validate_against_task(task)
        .err()
        .map(|violation| violation.rule)
}

#[test]
fn passed_record_serializes_with_every_schema_key() {
    let record = passed_record();
    assert_eq!(record.validate(), Ok(()));

    let value = serde_json::to_value(&record).expect("record serializes");
    let object = value.as_object().expect("record object");
    let keys: BTreeSet<&str> = object.keys().map(String::as_str).collect();
    let expected: BTreeSet<&str> = [
        "schemaVersion",
        "recordId",
        "kind",
        "createdAt",
        "taskSource",
        "task",
        "candidate",
        "outcome",
        "stage",
        "checks",
        "error",
        "timing",
        "environment",
        "config",
        "cleanup",
        "artifacts",
        "warnings",
        "parentRecordId",
    ]
    .into_iter()
    .collect();
    assert_eq!(keys, expected, "record must serialize every schema key");
    assert_eq!(object.get("parentRecordId"), Some(&Value::Null));
    assert_eq!(
        object.get("checks").and_then(Value::as_array).map(Vec::len),
        Some(3)
    );
    assert_eq!(
        object
            .get("checks")
            .and_then(|checks| checks.get(0))
            .cloned(),
        Some(json!({
            "id": "goal-5000",
            "kind": "goal",
            "executed": true,
            "status": "pass",
            "detail": null
        }))
    );
    assert_eq!(
        serde_json::from_value::<GradeRecord>(value).ok(),
        Some(record.clone())
    );

    let json = record.to_json_pretty().ok();
    assert_eq!(
        json.as_ref().map(|text| text.trim_end().ends_with('}')),
        Some(true)
    );
    assert_eq!(
        json.as_deref()
            .and_then(|text| GradeRecord::from_json_bytes(text.as_bytes()).ok()),
        Some(record)
    );

    let record = passed_record();
    let mut value = serde_json::to_value(&record).expect("record serializes");
    value
        .as_object_mut()
        .expect("record object")
        .insert("surprise".to_string(), json!(1));
    assert!(
        serde_json::from_value::<GradeRecord>(value).is_err(),
        "unknown fields must be rejected"
    );

    let record = passed_record();
    let mut value = serde_json::to_value(&record).expect("record serializes");
    value
        .as_object_mut()
        .expect("record object")
        .remove("timing");
    assert!(
        serde_json::from_value::<GradeRecord>(value).is_err(),
        "missing required keys must be rejected"
    );
}

#[test]
fn early_task_input_record_has_null_task_and_empty_checks() {
    let record = task_input_record();
    assert_eq!(record.validate(), Ok(()));

    let value = serde_json::to_value(&record).expect("record serializes");
    assert_eq!(value["task"], Value::Null);
    assert_eq!(value["taskSource"], Value::Null);
    assert_eq!(value["candidate"], Value::Null);
    assert_eq!(value["checks"], json!([]));
    assert_eq!(value["config"]["timeoutSeconds"], Value::Null);
    assert_eq!(value["cleanup"]["attempted"], json!(false));
    assert_eq!(value["cleanup"]["containerRemoved"], Value::Null);
    assert_eq!(value["outcome"], json!("error"));
    assert_eq!(value["stage"], json!("task-input"));
    assert_eq!(value["error"]["stage"], json!("task-input"));
    assert_eq!(value["error"]["code"], json!("task-parse"));
    assert_eq!(value["environment"]["imageId"], Value::Null);
    assert_eq!(value["environment"]["baselineSha"], Value::Null);
    assert_eq!(value["environment"]["containerId"], Value::Null);
}

#[test]
fn failed_record_requires_executed_failure() {
    assert_eq!(failed_record().validate(), Ok(()));

    let mut all_pass = failed_record();
    all_pass.checks = executed_checks(&[CheckStatus::Pass, CheckStatus::Pass, CheckStatus::Pass]);
    assert_eq!(rule_of(&all_pass), Some(rules::FAILED));

    let mut unexecuted = failed_record();
    unexecuted.checks = unexecuted_checks();
    assert_eq!(rule_of(&unexecuted), Some(rules::FAILED));
}

#[test]
fn patch_failure_records_are_valid() {
    assert_eq!(patch_scope_record().validate(), Ok(()));
    assert_eq!(patch_apply_record().validate(), Ok(()));
}

#[test]
fn error_records_are_valid() {
    assert_eq!(environment_error_record().validate(), Ok(()));
    assert_eq!(grading_incomplete_record().validate(), Ok(()));
    assert_eq!(entrypoint_nonzero_record().validate(), Ok(()));
    assert_eq!(task_input_record().validate(), Ok(()));
    assert_eq!(regrade_input_record().validate(), Ok(()));
}

#[test]
fn regrade_record_with_parent_is_valid() {
    let record = regrade_record();
    assert_eq!(record.validate(), Ok(()));
    assert_eq!(record.parent_record_id.as_deref(), Some(RECORD_ID));
    let value = serde_json::to_value(&record).expect("record serializes");
    assert_eq!(value["kind"], json!("regrade"));
    assert_eq!(value["parentRecordId"], json!(RECORD_ID));
}

#[test]
fn checks_cross_check_against_expected_checks() {
    let task = sample_task();
    assert_eq!(passed_record().validate_against_task(&task), Ok(()));

    let mut wrong_count = passed_record();
    wrong_count.checks.pop();
    assert_eq!(
        task_rule_of(&wrong_count, &task),
        Some(rules::CHECKS_CROSS_CHECK)
    );

    let mut wrong_id = passed_record();
    wrong_id.checks[1].id = "regression-5001".to_string();
    assert_eq!(
        task_rule_of(&wrong_id, &task),
        Some(rules::CHECKS_CROSS_CHECK)
    );

    let mut wrong_order = passed_record();
    wrong_order.checks.swap(0, 1);
    assert_eq!(
        task_rule_of(&wrong_order, &task),
        Some(rules::CHECKS_CROSS_CHECK)
    );

    let mut wrong_kind = passed_record();
    wrong_kind.checks[0].kind = CheckKind::Regression;
    assert_eq!(
        task_rule_of(&wrong_kind, &task),
        Some(rules::CHECKS_CROSS_CHECK)
    );

    let mut stale_snapshot = passed_record();
    stale_snapshot
        .task
        .as_mut()
        .expect("task snapshot")
        .image_digest = digest('9');
    assert_eq!(
        task_rule_of(&stale_snapshot, &task),
        Some(rules::TASK_SNAPSHOT)
    );
}

#[test]
fn rejects_duplicate_checks_and_ids() {
    let mut duplicate_entry = passed_record();
    let repeated = duplicate_entry.checks[1].clone();
    duplicate_entry.checks[2] = repeated;
    assert_eq!(rule_of(&duplicate_entry), Some(rules::CHECKS_DUPLICATE));

    let mut duplicate_id = failed_record();
    duplicate_id.checks[1] = CheckResult::executed("goal-5000", CheckKind::Goal, CheckStatus::Fail);
    assert_eq!(rule_of(&duplicate_id), Some(rules::CHECKS_DUPLICATE_ID));
}

#[test]
fn rejects_inconsistent_stage_and_error() {
    let mut unexpected_error = passed_record();
    unexpected_error.error = Some(RecordError {
        stage: Stage::Internal,
        code: Some(ErrorCode::Internal),
        message: "boom".to_string(),
    });
    assert_eq!(rule_of(&unexpected_error), Some(rules::STAGE_ERROR));

    let mut missing_error = environment_error_record();
    missing_error.error = None;
    assert_eq!(rule_of(&missing_error), Some(rules::STAGE_ERROR));

    let mut mismatched_stage = environment_error_record();
    mismatched_stage.error = Some(RecordError {
        stage: Stage::TaskInput,
        code: Some(ErrorCode::TaskParse),
        message: "boom".to_string(),
    });
    assert_eq!(rule_of(&mismatched_stage), Some(rules::STAGE_ERROR));
}

#[test]
fn rejects_stage_outcome_mismatch() {
    let mut scope_error = patch_scope_record();
    scope_error.outcome = Outcome::Error;
    assert_eq!(rule_of(&scope_error), Some(rules::STAGE_OUTCOME));

    let mut environment_failed = environment_error_record();
    environment_failed.outcome = Outcome::Failed;
    assert_eq!(rule_of(&environment_failed), Some(rules::STAGE_OUTCOME));
}

#[test]
fn rejects_container_facts_before_container_creation() {
    let mut input_image = task_input_record();
    input_image.environment.image_id = Some(digest('e'));
    assert_eq!(rule_of(&input_image), Some(rules::STAGE_CONTAINER_FACTS));

    let mut input_baseline = task_input_record();
    input_baseline.environment.baseline_sha = Some(COMMIT.to_string());
    assert_eq!(rule_of(&input_baseline), Some(rules::STAGE_CONTAINER_FACTS));

    let mut input_container = task_input_record();
    input_container.environment.container_id = Some("0123456789ab".to_string());
    assert_eq!(
        rule_of(&input_container),
        Some(rules::STAGE_CONTAINER_FACTS)
    );

    let mut scope_container = patch_scope_record();
    scope_container.environment.container_id = Some("0123456789ab".to_string());
    assert_eq!(
        rule_of(&scope_container),
        Some(rules::STAGE_CONTAINER_FACTS)
    );

    let mut scope_baseline = patch_scope_record();
    scope_baseline.environment.baseline_sha = Some(COMMIT.to_string());
    assert_eq!(rule_of(&scope_baseline), Some(rules::STAGE_CONTAINER_FACTS));

    let mut regrade_image = regrade_input_record();
    regrade_image.environment.image_id = Some(digest('e'));
    assert_eq!(rule_of(&regrade_image), Some(rules::STAGE_CONTAINER_FACTS));
}

#[test]
fn rejects_cleanup_without_boolean_removal_result() {
    let mut missing_result = passed_record();
    missing_result.cleanup = Cleanup {
        attempted: true,
        container_removed: None,
        message: None,
    };
    assert_eq!(rule_of(&missing_result), Some(rules::CLEANUP_RESULT));

    let mut unrequested_result = passed_record();
    unrequested_result.cleanup = Cleanup {
        attempted: false,
        container_removed: Some(true),
        message: None,
    };
    assert_eq!(rule_of(&unrequested_result), Some(rules::CLEANUP_RESULT));
}

#[test]
fn rejects_removal_failure_without_warning() {
    let mut record = patch_apply_record();
    record.cleanup = Cleanup {
        attempted: true,
        container_removed: Some(false),
        message: Some("docker rm timed out after 10s".to_string()),
    };
    record.warnings = Vec::new();
    assert_eq!(rule_of(&record), Some(rules::CLEANUP_WARNING));

    record.warnings = vec!["container removal failed: docker rm timed out after 10s".to_string()];
    assert_eq!(record.validate(), Ok(()));
}

#[test]
fn rejects_parent_record_id_violations() {
    let mut grade_with_parent = passed_record();
    grade_with_parent.parent_record_id = Some(RECORD_ID.to_string());
    assert_eq!(rule_of(&grade_with_parent), Some(rules::PARENT_RECORD_ID));

    let mut regrade_without_parent = regrade_record();
    regrade_without_parent.parent_record_id = None;
    assert_eq!(
        rule_of(&regrade_without_parent),
        Some(rules::PARENT_RECORD_ID)
    );

    let mut regrade_empty_parent = regrade_record();
    regrade_empty_parent.parent_record_id = Some(String::new());
    assert_eq!(
        rule_of(&regrade_empty_parent),
        Some(rules::PARENT_RECORD_ID)
    );

    assert_eq!(regrade_input_record().validate(), Ok(()));
}

#[test]
fn rejects_task_null_outside_input_stages() {
    let mut environment_without_task = environment_error_record();
    environment_without_task.task = None;
    assert_eq!(rule_of(&environment_without_task), Some(rules::TASK_NULL));

    let mut input_with_checks = task_input_record();
    input_with_checks.checks =
        executed_checks(&[CheckStatus::Pass, CheckStatus::Pass, CheckStatus::Pass]);
    assert_eq!(rule_of(&input_with_checks), Some(rules::TASK_NULL));
}

#[test]
fn rejects_candidate_null_outside_input_stages() {
    let mut record = environment_error_record();
    record.candidate = None;
    assert_eq!(rule_of(&record), Some(rules::CANDIDATE_NULL));
}

#[test]
fn rejects_missing_checks_for_parsed_tasks() {
    let mut record = grading_incomplete_record();
    record.checks = Vec::new();
    assert_eq!(rule_of(&record), Some(rules::CHECKS_REQUIRED));

    assert_eq!(entrypoint_nonzero_record().validate(), Ok(()));

    let mut read_timeout = entrypoint_nonzero_record();
    read_timeout.error = Some(RecordError {
        stage: Stage::GradingIncomplete,
        code: Some(ErrorCode::ResultReadTimeout),
        message: "results could not be read within 10s".to_string(),
    });
    assert_eq!(read_timeout.validate(), Ok(()));
}

#[test]
fn rejects_check_executed_status_mismatch() {
    let mut missing_status = environment_error_record();
    missing_status.checks[0] = CheckResult {
        id: "goal-5000".to_string(),
        kind: CheckKind::Goal,
        executed: true,
        status: None,
        detail: None,
    };
    assert_eq!(rule_of(&missing_status), Some(rules::CHECK_EXECUTED_STATUS));

    let mut unexpected_status = environment_error_record();
    unexpected_status.checks[0] = CheckResult {
        id: "goal-5000".to_string(),
        kind: CheckKind::Goal,
        executed: false,
        status: Some(CheckStatus::Pass),
        detail: None,
    };
    assert_eq!(
        rule_of(&unexpected_status),
        Some(rules::CHECK_EXECUTED_STATUS)
    );
}

#[test]
fn rejects_config_timeout_for_completed_stages() {
    let mut passed = passed_record();
    passed.config = Config::unresolved();
    assert_eq!(rule_of(&passed), Some(rules::CONFIG_TIMEOUT));

    let mut failed = failed_record();
    failed.config = Config::unresolved();
    assert_eq!(rule_of(&failed), Some(rules::CONFIG_TIMEOUT));

    let mut incomplete = grading_incomplete_record();
    incomplete.config = Config::unresolved();
    assert_eq!(rule_of(&incomplete), Some(rules::CONFIG_TIMEOUT));

    let mut scope = patch_scope_record();
    scope.config = Config::unresolved();
    assert_eq!(
        scope.validate(),
        Ok(()),
        "patch-scope records may omit the grading timeout"
    );
}

#[test]
fn rejects_error_code_not_allowed_for_stage() {
    let mut record = environment_error_record();
    record.error = Some(RecordError {
        stage: Stage::Environment,
        code: Some(ErrorCode::MissingCheck),
        message: "wrong bucket".to_string(),
    });
    assert_eq!(rule_of(&record), Some(rules::ERROR_CODE_STAGE));

    let mut without_code = environment_error_record();
    without_code.error = Some(RecordError {
        stage: Stage::Environment,
        code: None,
        message: "unclassified failure".to_string(),
    });
    assert_eq!(without_code.validate(), Ok(()));
}

#[test]
fn rejects_relative_task_source() {
    let mut relative_file = passed_record();
    relative_file.task_source = Some(TaskSource {
        file: "task.json".to_string(),
        base_dir: abs("base"),
        digest: Some(digest('f')),
    });
    assert_eq!(rule_of(&relative_file), Some(rules::TASK_SOURCE_ABSOLUTE));

    let mut relative_base = passed_record();
    relative_base.task_source = Some(TaskSource {
        file: abs("task.json"),
        base_dir: "base".to_string(),
        digest: Some(digest('f')),
    });
    assert_eq!(rule_of(&relative_base), Some(rules::TASK_SOURCE_ABSOLUTE));
}

#[test]
fn rejects_invalid_timestamps() {
    let mut created = passed_record();
    created.created_at = "2026-11-25 01:02:03".to_string();
    assert_eq!(rule_of(&created), Some(rules::CREATED_AT));

    let mut started = passed_record();
    started.timing = Timing::between("yesterday", FINISH, 10);
    assert_eq!(rule_of(&started), Some(rules::TIMING));

    let mut finished = passed_record();
    finished.timing = Timing::between(TS, "2026-11-25T01:02:05+08:00", 10);
    assert_eq!(rule_of(&finished), Some(rules::TIMING));
}

#[test]
fn rejects_wrong_schema_version() {
    let mut record = passed_record();
    record.schema_version = 2;
    assert_eq!(rule_of(&record), Some(rules::SCHEMA_VERSION));
}

#[test]
fn rejects_candidate_field_combinations() {
    let mut baseline_with_file = passed_record();
    baseline_with_file.candidate = Some(Candidate {
        kind: CandidateKind::Baseline,
        file_name: Some("candidate.patch".to_string()),
        sha256: None,
        bytes: None,
    });
    assert_eq!(rule_of(&baseline_with_file), Some(rules::CANDIDATE_FIELDS));

    let mut patch_without_digest = passed_record();
    patch_without_digest.candidate = Some(Candidate {
        kind: CandidateKind::Patch,
        file_name: Some("candidate.patch".to_string()),
        sha256: None,
        bytes: Some(12),
    });
    assert_eq!(
        rule_of(&patch_without_digest),
        Some(rules::CANDIDATE_FIELDS)
    );

    let mut patch_without_name = passed_record();
    patch_without_name.candidate = Some(Candidate {
        kind: CandidateKind::Patch,
        file_name: None,
        sha256: Some(digest('d')),
        bytes: Some(12),
    });
    assert_eq!(rule_of(&patch_without_name), Some(rules::CANDIDATE_FIELDS));
}

#[test]
fn record_dir_and_leaf_match() {
    let record = passed_record();
    assert_eq!(
        record::record_dir(Path::new("runs"), &record.record_id),
        PathBuf::from("runs").join(RECORD_ID)
    );

    let temp = TempDir::new().expect("tempdir");
    assert_eq!(record.verify_dir(&temp.path().join(RECORD_ID)), Ok(()));
    assert_eq!(
        record
            .verify_dir(
                &temp
                    .path()
                    .join("20261125T010203Z-shipping-threshold-ffffff")
            )
            .err()
            .map(|violation| violation.rule),
        Some(rules::RECORD_ID_DIRECTORY)
    );
}

#[test]
fn write_and_read_record_roundtrip() {
    let temp = TempDir::new().expect("tempdir");
    let record = passed_record();
    let dir = record::record_dir(temp.path(), &record.record_id);

    assert_eq!(record::write_record(&dir, &record), Ok(()));
    assert!(dir.join("record.json").is_file(), "record.json must exist");
    assert_eq!(record::read_record(&dir).ok(), Some(record));
}

#[test]
fn read_record_rejects_malformed_json() {
    let temp = TempDir::new().expect("tempdir");
    let record = passed_record();
    let dir = record::record_dir(temp.path(), &record.record_id);
    fs::create_dir_all(&dir).expect("record dir");
    fs::write(dir.join("record.json"), b"{\"schemaVersion\":1}").expect("write record");

    assert_eq!(
        record::read_record(&dir)
            .err()
            .map(|error| (error.stage, error.code)),
        Some((Stage::RegradeInput, Some(ErrorCode::RecordUnreadable)))
    );
}
