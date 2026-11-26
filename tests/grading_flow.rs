//! T015: end-to-end grading flow driven by [`FakeRunner`].
//!
//! Covers early records, patch failures, container/environment failures,
//! deadlines, result alignment, cleanup and independent runs without touching
//! a real Docker engine.

mod common;

use std::fs;
use std::path::Path;
use std::time::Duration;

use common::{
    fake_runner, fake_runner_with_container, results_all_pass, results_with_failure, TaskFixture,
    APPLICABLE_PATCH, BLANK_PATCH, NOT_APPLICABLE_PATCH, OUT_OF_SCOPE_PATCH,
};
use rpatchtrial::digest;
use rpatchtrial::docker::{
    CommandFailure, ContainerId, ContainerRunner, ContainerSpec, CopyInCall, DockerEnvironment,
    ExecOutput, FakeExec, FakeFailure, FakeRunner, ImageInspect, ProbeReport, PLATFORM_LINUX_AMD64,
};
use rpatchtrial::error::{ErrorCode, Stage};
use rpatchtrial::grading::{self, GradeOutcome};
use rpatchtrial::record::{self, CandidateKind, CheckStatus, Cleanup, Outcome};
use rpatchtrial::task;

/// `git apply` strips one path component (`-p1`), so this header names the
/// allowed `src/newfile.py` while the file actually lands at the repository
/// root; only the applied-scope check can see that.
const PREFIXED_NEW_FILE_PATCH: &str =
    "--- /dev/null\n+++ src/newfile.py\n@@ -0,0 +1 @@\n+print('hidden')\n";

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

fn stage_of(outcome: &GradeOutcome) -> (Option<Stage>, Option<ErrorCode>, i32) {
    (
        outcome.record.stage,
        outcome.record.error.as_ref().and_then(|error| error.code),
        outcome.exit_code,
    )
}

fn unexecuted(record: &rpatchtrial::record::GradeRecord) -> bool {
    !record.checks.is_empty() && record.checks.iter().all(|check| !check.executed)
}

fn with_failure(base: FakeRunner, failure: FakeFailure) -> FakeRunner {
    FakeRunner {
        failure: Some(failure),
        ..base
    }
}

#[test]
fn early_task_parse_error_records_without_task_or_checks() {
    let fixture = TaskFixture::new();
    fixture.write_task_raw("{ this is not json");

    let outcome = grading::grade(&fixture.baseline_request(), &FakeRunner::ready())
        .expect("a parse failure still writes a record");
    assert_written(&outcome);

    assert_eq!(outcome.exit_code, 2);
    assert_eq!(
        stage_of(&outcome),
        (Some(Stage::TaskInput), Some(ErrorCode::TaskParse), 2)
    );
    assert!(outcome.record.task.is_none());
    assert!(outcome.record.checks.is_empty());
    assert!(
        outcome.record.task_source.is_some(),
        "taskSource stays available when the file can be read"
    );
    assert_eq!(
        fs::read(outcome.record_dir.join("task.json")).expect("task snapshot"),
        b"{ this is not json",
        "the parse-error snapshot must reuse the bytes that were read"
    );
    assert_eq!(
        outcome
            .record
            .task_source
            .as_ref()
            .and_then(|source| source.digest.as_deref()),
        Some(digest::sha256_digest(b"{ this is not json").as_str())
    );
    assert_eq!(outcome.record.outcome, Outcome::Error);
    assert_eq!(outcome.record.cleanup, Cleanup::not_attempted());
    assert_eq!(outcome.record.environment.image_id, None);
    assert_eq!(outcome.record.environment.baseline_sha, None);
    assert_eq!(outcome.record.environment.container_id, None);
    assert_eq!(outcome.record.config.timeout_seconds, None);
}

#[test]
fn task_schema_errors_are_task_input() {
    let fixture = TaskFixture::new();
    let mut value = fixture.task_value();
    value["image"]["platform"] = serde_json::json!("linux/arm64");
    fixture.write_task_json(&value);

    let outcome = grading::grade(&fixture.baseline_request(), &FakeRunner::ready())
        .expect("a schema failure still writes a record");
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (Some(Stage::TaskInput), Some(ErrorCode::TaskSchema), 2)
    );
    assert!(outcome.record.task.is_none());
    assert!(outcome.record.checks.is_empty());
    assert_eq!(outcome.record.cleanup, Cleanup::not_attempted());
}

#[test]
fn parsed_task_input_failures_keep_unexecuted_checks() {
    let fixture = TaskFixture::new();

    let mut missing_commit = fixture.task_value();
    missing_commit["baseline"]["commit"] = serde_json::json!("0".repeat(40));
    fixture.write_task_json(&missing_commit);
    let outcome = grading::grade(&fixture.baseline_request(), &FakeRunner::ready())
        .expect("baseline failure writes a record");
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (Some(Stage::TaskInput), Some(ErrorCode::BaselineMissing), 2)
    );
    assert!(outcome.record.task.is_some());
    assert!(unexecuted(&outcome.record));
    assert_eq!(
        outcome.record.environment.container_id, None,
        "no container may exist for a baseline failure"
    );
    assert_eq!(outcome.record.cleanup, Cleanup::not_attempted());
    assert_eq!(outcome.record.config.timeout_seconds, Some(600));

    let mut bad_digest = fixture.task_value();
    bad_digest["grading"]["testsDigest"] = serde_json::json!(common::digest('c'));
    fixture.write_task_json(&bad_digest);
    let outcome = grading::grade(&fixture.baseline_request(), &FakeRunner::ready())
        .expect("materials failure writes a record");
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (
            Some(Stage::TaskInput),
            Some(ErrorCode::TestsDigestMismatch),
            2
        )
    );
    assert!(unexecuted(&outcome.record));
}

#[test]
fn non_repository_baseline_is_an_anchor_error() {
    let fixture = TaskFixture::new();
    fs::create_dir_all(fixture.root.join("not-a-repo")).expect("directory");
    let mut value = fixture.task_value();
    value["baseline"]["repository"] = serde_json::json!("not-a-repo");
    fixture.write_task_json(&value);

    let outcome = grading::grade(&fixture.baseline_request(), &FakeRunner::ready())
        .expect("anchor failures write a record");
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (Some(Stage::TaskInput), Some(ErrorCode::AnchorInvalid), 2),
        "a baseline path that is not a Git work tree is an input-anchor failure"
    );
    assert!(outcome.record.task.is_some());
    assert!(unexecuted(&outcome.record));
    assert_eq!(outcome.record.cleanup, Cleanup::not_attempted());
    assert_eq!(outcome.record.environment.container_id, None);
}

#[test]
fn patch_scope_failure_is_failed_exit_one_without_executed_checks() {
    let fixture = TaskFixture::new();
    let patch = fixture.write_patch("out-of-scope.patch", OUT_OF_SCOPE_PATCH);

    let outcome = grading::grade(
        &fixture.patch_request(&patch),
        &fake_runner(&fixture.commit, ""),
    )
    .expect("scope failure writes a record");
    assert_written(&outcome);

    assert_eq!(outcome.exit_code, 1);
    assert_eq!(
        stage_of(&outcome),
        (Some(Stage::PatchScope), Some(ErrorCode::PathNotAllowed), 1)
    );
    assert_eq!(outcome.record.outcome, Outcome::Failed);
    assert!(unexecuted(&outcome.record));
    assert_eq!(
        outcome
            .record
            .candidate
            .as_ref()
            .map(|candidate| candidate.kind),
        Some(CandidateKind::Patch)
    );
    assert_eq!(
        outcome.record.environment.container_id, None,
        "scope is checked before any container work"
    );
    assert_eq!(outcome.record.environment.image_id, None);
    assert_eq!(outcome.record.environment.baseline_sha, None);
    assert_eq!(outcome.record.cleanup, Cleanup::not_attempted());
}

#[test]
fn patch_apply_failure_is_failed_exit_one_and_cleans_up() {
    let fixture = TaskFixture::new();
    let patch = fixture.write_patch("not-applicable.patch", NOT_APPLICABLE_PATCH);
    let runner = fake_runner(&fixture.commit, "")
        .with_exec(rpatchtrial::docker::FakeExec::status("apply", 1));

    let outcome = grading::grade(&fixture.patch_request(&patch), &runner)
        .expect("apply failure writes a record");
    assert_written(&outcome);

    assert_eq!(outcome.exit_code, 1);
    assert_eq!(
        stage_of(&outcome),
        (
            Some(Stage::PatchApply),
            Some(ErrorCode::PatchApplyFailed),
            1
        )
    );
    assert_eq!(outcome.record.outcome, Outcome::Failed);
    assert!(unexecuted(&outcome.record));
    assert!(outcome.record.cleanup.attempted);
    assert_eq!(outcome.record.cleanup.container_removed, Some(true));
    assert_eq!(
        outcome.record.environment.container_id.as_deref(),
        Some("fake-container")
    );
}

#[test]
fn host_applied_scope_rejects_paths_the_declared_headers_hide() {
    let fixture = TaskFixture::new();
    let mut value = fixture.task_value();
    value["allowedPaths"] = serde_json::json!(["src/shipping.py", "src/newfile.py"]);
    fixture.write_task_json(&value);
    let patch = fixture.write_patch("prefixed.patch", PREFIXED_NEW_FILE_PATCH);

    let runner = fake_runner(&fixture.commit, &results_all_pass());
    let outcome = grading::grade(&fixture.patch_request(&patch), &runner)
        .expect("the applied-scope check writes a record");
    assert_written(&outcome);

    assert_eq!(outcome.exit_code, 1);
    assert_eq!(
        stage_of(&outcome),
        (Some(Stage::PatchScope), Some(ErrorCode::PathNotAllowed), 1)
    );
    assert_eq!(outcome.record.outcome, Outcome::Failed);
    assert!(unexecuted(&outcome.record));
    assert_eq!(
        outcome
            .record
            .error
            .as_ref()
            .map(|error| error.message.contains("newfile.py")),
        Some(true),
        "the applied out-of-scope path must be named"
    );
    assert_eq!(
        outcome.record.cleanup,
        Cleanup::not_attempted(),
        "the scope decision must happen before a container exists"
    );
    assert_eq!(outcome.record.environment.container_id, None);
    assert_eq!(outcome.record.environment.image_id, None);
    assert_eq!(outcome.record.environment.baseline_sha, None);
    assert!(
        runner.copied_inputs().is_empty(),
        "no staged input may reach a container"
    );
}

#[test]
fn container_scope_contradiction_is_internal_with_container_facts() {
    let fixture = TaskFixture::new();
    let patch = fixture.write_patch("applicable.patch", APPLICABLE_PATCH);
    // The host applied-scope check accepts this patch; the container reports
    // an untracked out-of-scope path instead.
    let runner = fake_runner(&fixture.commit, &results_all_pass()).with_exec(FakeExec::stdout(
        "status --porcelain",
        "?? tests/test_shipping.py\0",
    ));

    let outcome = grading::grade(&fixture.patch_request(&patch), &runner)
        .expect("a container-only scope contradiction writes a record");
    assert_written(&outcome);
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(
        stage_of(&outcome),
        (Some(Stage::Internal), Some(ErrorCode::Internal), 2),
        "the host check already accepted the applied scope"
    );
    assert_eq!(outcome.record.outcome, Outcome::Error);
    assert!(unexecuted(&outcome.record));
    assert_eq!(
        outcome
            .record
            .error
            .as_ref()
            .map(|error| error.message.contains("tests/test_shipping.py")),
        Some(true),
        "the contradicted path must be named"
    );
    assert_eq!(
        outcome.record.environment.container_id.as_deref(),
        Some("fake-container"),
        "real container facts must survive the contradiction"
    );
    assert_eq!(
        outcome.record.environment.baseline_sha.as_deref(),
        Some(fixture.commit.as_str())
    );
    assert_eq!(
        outcome.record.environment.image_id,
        Some(common::digest('8'))
    );
    assert!(outcome.record.cleanup.attempted);
    assert_eq!(outcome.record.cleanup.container_removed, Some(true));
}

#[test]
fn container_ignored_path_contradiction_is_internal_too() {
    let fixture = TaskFixture::new();
    let patch = fixture.write_patch("applicable.patch", APPLICABLE_PATCH);
    let runner = fake_runner(&fixture.commit, &results_all_pass()).with_exec(FakeExec::stdout(
        "status --porcelain",
        "!! tests/ignored.py\0",
    ));

    let outcome = grading::grade(&fixture.patch_request(&patch), &runner)
        .expect("an ignored container-only write writes a record");
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (Some(Stage::Internal), Some(ErrorCode::Internal), 2)
    );
    assert!(unexecuted(&outcome.record));
    assert_eq!(
        outcome.record.environment.container_id.as_deref(),
        Some("fake-container")
    );
    assert_eq!(outcome.record.cleanup.container_removed, Some(true));
    assert_eq!(
        outcome
            .record
            .error
            .as_ref()
            .map(|error| error.message.contains("tests/ignored.py")),
        Some(true)
    );
}

#[test]
fn post_apply_scope_probe_failure_preserves_container_facts() {
    let fixture = TaskFixture::new();
    let patch = fixture.write_patch("applicable.patch", APPLICABLE_PATCH);
    let runner = fake_runner(&fixture.commit, &results_all_pass())
        .with_exec(FakeExec::status("status --porcelain", 1));

    let outcome = grading::grade(&fixture.patch_request(&patch), &runner)
        .expect("scope probe failure writes a record");
    assert_written(&outcome);
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(
        stage_of(&outcome),
        (Some(Stage::Internal), Some(ErrorCode::Internal), 2)
    );
    assert_eq!(
        outcome.record.environment.container_id.as_deref(),
        Some("fake-container")
    );
    assert_eq!(
        outcome.record.environment.baseline_sha.as_deref(),
        Some(fixture.commit.as_str())
    );
    assert!(outcome.record.cleanup.attempted);
    assert_eq!(outcome.record.cleanup.container_removed, Some(true));
}

#[test]
fn materials_seal_failure_is_environment() {
    let fixture = TaskFixture::new();
    let runner = fake_runner(&fixture.commit, "").with_exec(FakeExec::status("chmod -R a-w", 1));

    let outcome = grading::grade(&fixture.baseline_request(), &runner)
        .expect("a failed seal writes a record");
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (
            Some(Stage::Environment),
            Some(ErrorCode::MaterialsNotReadonly),
            2
        )
    );
    assert!(unexecuted(&outcome.record));
    assert_eq!(outcome.record.cleanup.container_removed, Some(true));
}

#[test]
fn bundle_creation_fails_before_any_container_exists() {
    let fixture = TaskFixture::new();
    // `for-each-ref` warns about the broken ref but still reports the baseline;
    // `git bundle create --all` then fails, so the host transport stops first.
    let broken = fixture.repo.join(".git/refs/heads/broken");
    fs::create_dir_all(broken.parent().expect("ref parent")).expect("ref directory");
    fs::write(&broken, "not-a-sha\n").expect("broken ref");

    let runner = FakeRunner::failing(FakeFailure::Start);
    let outcome = grading::grade(&fixture.baseline_request(), &runner)
        .expect("a bundle failure writes a record");
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (Some(Stage::Internal), Some(ErrorCode::Internal), 2)
    );
    assert_eq!(
        outcome.record.environment.container_id, None,
        "the bundle must be built before the container starts"
    );
    assert_eq!(outcome.record.environment.image_id, None);
    assert_eq!(outcome.record.environment.docker_context, None);
    assert_eq!(outcome.record.environment.baseline_sha, None);
    assert_eq!(outcome.record.cleanup, Cleanup::not_attempted());
}

#[test]
fn container_start_failure_is_environment_without_cleanup() {
    let fixture = TaskFixture::new();
    let runner = FakeRunner::failing(FakeFailure::Start);

    let outcome = grading::grade(&fixture.baseline_request(), &runner)
        .expect("start failure writes a record");
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (
            Some(Stage::Environment),
            Some(ErrorCode::ContainerStartFailed),
            2
        )
    );
    assert!(unexecuted(&outcome.record));
    assert_eq!(outcome.record.cleanup, Cleanup::not_attempted());
    assert_eq!(outcome.record.environment.container_id, None);
}

#[test]
fn readiness_failure_is_environment_and_cleans_up() {
    let fixture = TaskFixture::new();
    let runner = with_failure(fake_runner(&fixture.commit, ""), FakeFailure::Readiness);

    let outcome = grading::grade(&fixture.baseline_request(), &runner)
        .expect("readiness failure writes a record");
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (
            Some(Stage::Environment),
            Some(ErrorCode::ReadinessTimeout),
            2
        )
    );
    assert!(unexecuted(&outcome.record));
    assert!(outcome.record.cleanup.attempted);
    assert_eq!(outcome.record.cleanup.container_removed, Some(true));
    assert_eq!(
        outcome.record.environment.container_id.as_deref(),
        Some("fake-container")
    );
}

#[test]
fn materials_failures_are_environment_and_clean_up() {
    let fixture = TaskFixture::new();

    let writable = FakeRunner {
        materials_writable: true,
        ..fake_runner(&fixture.commit, "")
    };
    let outcome = grading::grade(&fixture.baseline_request(), &writable)
        .expect("read-only failure writes a record");
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (
            Some(Stage::Environment),
            Some(ErrorCode::MaterialsNotReadonly),
            2
        )
    );
    assert_eq!(outcome.record.cleanup.container_removed, Some(true));

    let copy_failure = with_failure(fake_runner(&fixture.commit, ""), FakeFailure::Copy);
    let outcome = grading::grade(&fixture.baseline_request(), &copy_failure)
        .expect("copy failure writes a record");
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (
            Some(Stage::Environment),
            Some(ErrorCode::MaterialsCopyFailed),
            2
        )
    );
    assert!(unexecuted(&outcome.record));
    assert_eq!(outcome.record.cleanup.container_removed, Some(true));
}

#[test]
fn incomplete_materials_probe_is_environment_not_a_pass() {
    let fixture = TaskFixture::new();

    let probe_incomplete = FakeRunner {
        materials_probe_status: Some(3),
        ..fake_runner(&fixture.commit, &results_all_pass())
    };
    let outcome = grading::grade(&fixture.baseline_request(), &probe_incomplete)
        .expect("an incomplete probe writes a record");
    assert_written(&outcome);
    assert_eq!(outcome.record.outcome, Outcome::Error);
    assert_eq!(
        stage_of(&outcome),
        (
            Some(Stage::Environment),
            Some(ErrorCode::MaterialsNotReadonly),
            2
        ),
        "a probe that could not complete must never read as a pass"
    );
    assert!(unexecuted(&outcome.record));
    assert_eq!(
        outcome
            .record
            .error
            .as_ref()
            .map(|error| error.message.contains("could not complete")),
        Some(true),
        "the record must name the incomplete probe"
    );
    assert_eq!(outcome.record.cleanup.container_removed, Some(true));
}

#[test]
fn image_failures_are_environment_without_cleanup() {
    let fixture = TaskFixture::new();

    let mut missing = fake_runner(&fixture.commit, "");
    missing.image = None;
    let outcome = grading::grade(&fixture.baseline_request(), &missing)
        .expect("missing image writes a record");
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (
            Some(Stage::Environment),
            Some(ErrorCode::ImageUnavailable),
            2
        )
    );
    assert_eq!(outcome.record.cleanup, Cleanup::not_attempted());

    let mismatched = fake_runner(&fixture.commit, "").with_image(ImageInspect {
        id: common::digest('1'),
        repo_digests: vec![format!("rust@{}", fixture.image_digest)],
        platform: "linux/arm64".to_string(),
    });
    let outcome = grading::grade(&fixture.baseline_request(), &mismatched)
        .expect("platform mismatch writes a record");
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (
            Some(Stage::Environment),
            Some(ErrorCode::ImagePlatformMismatch),
            2
        )
    );
    assert_eq!(outcome.record.cleanup, Cleanup::not_attempted());
}

#[test]
fn baseline_checkout_mismatch_is_environment() {
    let fixture = TaskFixture::new();
    let runner = fake_runner(&"0".repeat(40), "");

    let outcome = grading::grade(&fixture.baseline_request(), &runner)
        .expect("checkout mismatch writes a record");
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (
            Some(Stage::Environment),
            Some(ErrorCode::BaselineCheckoutMismatch),
            2
        )
    );
    assert_eq!(
        outcome.record.environment.baseline_sha, None,
        "baselineSha is recorded only after HEAD matches the fixed commit"
    );
    assert_eq!(outcome.record.cleanup.container_removed, Some(true));
}

#[test]
fn result_read_timeout_is_grading_incomplete() {
    let fixture = TaskFixture::new();
    let runner = with_failure(fake_runner(&fixture.commit, ""), FakeFailure::ResultRead);

    let outcome =
        grading::grade(&fixture.baseline_request(), &runner).expect("read timeout writes a record");
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (
            Some(Stage::GradingIncomplete),
            Some(ErrorCode::ResultReadTimeout),
            2
        )
    );
    assert!(outcome.record.checks.is_empty());
    assert_eq!(outcome.record.cleanup.container_removed, Some(true));
}

#[test]
fn grading_timeout_writes_record_with_override() {
    let fixture = TaskFixture::new();
    let runner = fake_runner(&fixture.commit, "")
        .with_exec(rpatchtrial::docker::FakeExec::timed_out("run_checks.py"));
    let mut request = fixture.baseline_request();
    request.timeout_seconds = Some(42);

    let outcome = grading::grade(&request, &runner).expect("timeout writes a record");
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (Some(Stage::GradingTimeout), Some(ErrorCode::Timeout), 2)
    );
    assert!(unexecuted(&outcome.record));
    assert_eq!(outcome.record.config.timeout_seconds, Some(42));
    assert_eq!(outcome.record.cleanup.container_removed, Some(true));
}

#[test]
fn entrypoint_nonzero_keeps_complete_results_but_gives_no_verdict() {
    let fixture = TaskFixture::new();
    let results = results_all_pass();
    let runner = fake_runner(&fixture.commit, &results)
        .with_exec(rpatchtrial::docker::FakeExec::status("run_checks.py", 7));

    let outcome = grading::grade(&fixture.baseline_request(), &runner)
        .expect("nonzero entrypoint writes a record");
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (
            Some(Stage::GradingIncomplete),
            Some(ErrorCode::EntrypointNonzero),
            2
        )
    );
    assert_eq!(outcome.record.outcome, Outcome::Error);
    assert_eq!(outcome.record.checks.len(), 3);
    assert!(
        outcome
            .record
            .checks
            .iter()
            .all(|check| check.executed && check.status == Some(CheckStatus::Pass)),
        "complete results stay as raw evidence"
    );
    let results_path = outcome.record_dir.join(
        outcome
            .record
            .artifacts
            .results
            .clone()
            .expect("results artifact"),
    );
    assert_eq!(
        fs::read_to_string(results_path).expect("results file"),
        results
    );
}

#[test]
fn cleanup_failure_only_adds_warnings() {
    let fixture = TaskFixture::new();
    let runner = FakeRunner {
        failure: Some(FakeFailure::Cleanup),
        ..fake_runner(&fixture.commit, &results_all_pass())
    };

    let outcome = grading::grade(&fixture.baseline_request(), &runner)
        .expect("cleanup failure still writes a record");
    assert_written(&outcome);
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.record.outcome, Outcome::Passed);
    assert_eq!(outcome.record.stage, None);
    assert!(outcome.record.cleanup.attempted);
    assert_eq!(outcome.record.cleanup.container_removed, Some(false));
    assert!(
        !outcome.record.warnings.is_empty(),
        "failed removal must add a warning"
    );
    assert!(outcome
        .record
        .checks
        .iter()
        .all(|check| check.executed && check.status == Some(CheckStatus::Pass)));
}

#[test]
fn entrypoint_nonzero_wins_over_result_read_failure() {
    let fixture = TaskFixture::new();
    let runner = FakeRunner {
        failure: Some(FakeFailure::ResultRead),
        ..fake_runner(&fixture.commit, "")
    }
    .with_exec(rpatchtrial::docker::FakeExec::status("run_checks.py", 7));

    let outcome = grading::grade(&fixture.baseline_request(), &runner)
        .expect("nonzero entrypoint writes a record");
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (
            Some(Stage::GradingIncomplete),
            Some(ErrorCode::EntrypointNonzero),
            2
        )
    );
    assert!(outcome.record.checks.is_empty());
    assert_eq!(outcome.record.cleanup.container_removed, Some(true));
}

#[test]
fn incomplete_result_sets_are_grading_incomplete() {
    let fixture = TaskFixture::new();
    let complete = results_all_pass();
    let missing = complete.lines().take(2).collect::<Vec<_>>().join("\n") + "\n";
    let duplicate = format!("{complete}{}\n", r#"{"id":"goal-5000","status":"pass"}"#);
    let unknown = format!("{complete}{}\n", r#"{"id":"extra-check","status":"pass"}"#);
    let reordered = [
        r#"{"id":"regression-4999","status":"pass"}"#,
        r#"{"id":"goal-5000","status":"pass"}"#,
        r#"{"id":"regression-5001","status":"pass"}"#,
    ]
    .join("\n")
        + "\n";
    let malformed_status = [
        r#"{"id":"goal-5000","status":"pass"}"#,
        r#"{"id":"regression-4999","status":"maybe"}"#,
        r#"{"id":"regression-5001","status":"pass"}"#,
    ]
    .join("\n")
        + "\n";

    let cases = [
        ("missing", missing, ErrorCode::MissingCheck),
        ("duplicate", duplicate, ErrorCode::DuplicateCheck),
        ("unknown", unknown, ErrorCode::UnknownCheck),
        ("order", reordered, ErrorCode::CheckOrderMismatch),
        (
            "malformed-status",
            malformed_status,
            ErrorCode::MalformedResult,
        ),
        (
            "malformed-json",
            "{\"id\":".to_string(),
            ErrorCode::MalformedResult,
        ),
    ];

    for (name, results, code) in cases {
        let runner = fake_runner(&fixture.commit, &results);
        let outcome = grading::grade(&fixture.baseline_request(), &runner)
            .unwrap_or_else(|error| panic!("{name} must write a record: {error}"));
        assert_written(&outcome);
        assert_eq!(
            stage_of(&outcome),
            (Some(Stage::GradingIncomplete), Some(code), 2),
            "unexpected outcome for {name}"
        );
        assert_eq!(
            outcome.record.checks.len(),
            3,
            "{name} keeps expected shape"
        );
        assert_eq!(outcome.record.outcome, Outcome::Error);
        assert_eq!(outcome.record.cleanup.container_removed, Some(true));
    }

    let runner = fake_runner(&fixture.commit, &results_all_pass());
    let outcome = grading::grade(&fixture.baseline_request(), &runner).expect("written");
    assert_eq!(outcome.record.outcome, Outcome::Passed);
}

#[test]
fn passing_and_failing_verdicts_are_fully_evidenced() {
    let fixture = TaskFixture::new();
    let loaded = task::load_task(&fixture.task_file).expect("valid task");

    let passing_runner =
        fake_runner_with_container(&fixture.commit, &results_all_pass(), "container-pass");
    let passing = grading::grade(&fixture.baseline_request(), &passing_runner)
        .expect("passing grade writes a record");
    assert_written(&passing);
    assert_eq!(passing.exit_code, 0);
    assert_eq!(passing.record.outcome, Outcome::Passed);
    assert_eq!(passing.record.stage, None);
    assert_eq!(passing.record.error, None);
    assert_eq!(passing.record.validate_against_task(&loaded.task), Ok(()));
    assert_eq!(passing.record.checks.len(), 3);
    assert!(passing
        .record
        .checks
        .iter()
        .all(|check| check.executed && check.status == Some(CheckStatus::Pass)));
    let expected_image_id = common::digest('8');
    assert_eq!(
        passing.record.environment.image_id.as_deref(),
        Some(expected_image_id.as_str())
    );
    assert_eq!(
        passing.record.environment.image_platform.as_deref(),
        Some(PLATFORM_LINUX_AMD64)
    );
    assert_eq!(
        passing.record.environment.baseline_sha.as_deref(),
        Some(fixture.commit.as_str())
    );
    assert_eq!(
        passing.record.environment.container_id.as_deref(),
        Some("container-pass")
    );
    assert_eq!(
        passing.record.environment.docker_context.as_deref(),
        Some("fake-context")
    );
    assert_eq!(
        passing.record.environment.docker_server_version.as_deref(),
        Some("fake-server")
    );
    assert_eq!(passing.record.config.timeout_seconds, Some(600));
    assert_eq!(passing.record.cleanup.container_removed, Some(true));
    assert_eq!(passing.record.artifacts.dir, ".");
    for artifact in [
        passing.record.artifacts.results.clone(),
        passing.record.artifacts.stdout.clone(),
        passing.record.artifacts.stderr.clone(),
    ] {
        let name = artifact.expect("grading artifacts are named");
        assert!(
            passing.record_dir.join(&name).is_file(),
            "{name} must exist"
        );
    }
    assert!(passing.record_dir.join("task.json").is_file());

    let failing_runner =
        fake_runner_with_container(&fixture.commit, &results_with_failure(), "container-fail");
    let failing = grading::grade(&fixture.baseline_request(), &failing_runner)
        .expect("failing grade writes a record");
    assert_written(&failing);
    assert_eq!(failing.exit_code, 1);
    assert_eq!(failing.record.outcome, Outcome::Failed);
    assert_eq!(failing.record.stage, None);
    assert_eq!(failing.record.error, None);
    assert_eq!(
        failing
            .record
            .checks
            .iter()
            .map(|check| check.status)
            .collect::<Vec<_>>(),
        vec![
            Some(CheckStatus::Pass),
            Some(CheckStatus::Fail),
            Some(CheckStatus::Pass)
        ]
    );
    assert_eq!(failing.record.validate_against_task(&loaded.task), Ok(()));
}

#[test]
fn blank_patch_and_baseline_are_equivalent() {
    let fixture = TaskFixture::new();
    let blank = fixture.write_patch("blank.patch", BLANK_PATCH);

    let baseline = grading::grade(
        &fixture.baseline_request(),
        &fake_runner(&fixture.commit, &results_all_pass()),
    )
    .expect("baseline writes a record");
    let blank_patch = grading::grade(
        &fixture.patch_request(&blank),
        &fake_runner(&fixture.commit, &results_all_pass()),
    )
    .expect("blank patch writes a record");

    assert_written(&baseline);
    assert_written(&blank_patch);
    assert_eq!(baseline.record.outcome, Outcome::Passed);
    assert_eq!(blank_patch.record.outcome, Outcome::Passed);
    for outcome in [&baseline, &blank_patch] {
        let candidate = outcome.record.candidate.as_ref().expect("candidate");
        assert_eq!(candidate.kind, CandidateKind::Baseline);
        assert_eq!(candidate.file_name, None);
        assert_eq!(candidate.sha256, None);
        assert_eq!(candidate.bytes, None);
        assert_eq!(outcome.record.artifacts.patch, None);
    }
    assert_eq!(baseline.record.checks, blank_patch.record.checks);
}

#[test]
fn two_grades_use_distinct_containers_and_identical_inputs() {
    let fixture = TaskFixture::new();
    let first = grading::grade(
        &fixture.baseline_request(),
        &fake_runner_with_container(&fixture.commit, &results_all_pass(), "container-1"),
    )
    .expect("first grade");
    let second = grading::grade(
        &fixture.baseline_request(),
        &fake_runner_with_container(&fixture.commit, &results_all_pass(), "container-2"),
    )
    .expect("second grade");
    assert_written(&first);
    assert_written(&second);

    assert_ne!(first.record.record_id, second.record.record_id);
    assert_ne!(first.record_dir, second.record_dir);
    assert_eq!(
        first.record.task.as_ref().map(|task| &task.baseline_commit),
        second
            .record
            .task
            .as_ref()
            .map(|task| &task.baseline_commit)
    );
    assert_eq!(
        first.record.task.as_ref().map(|task| &task.image_digest),
        second.record.task.as_ref().map(|task| &task.image_digest)
    );
    assert_eq!(
        first.record.task.as_ref().map(|task| &task.tests_digest),
        second.record.task.as_ref().map(|task| &task.tests_digest)
    );
    assert_eq!(first.record.checks, second.record.checks);
    assert_ne!(
        first.record.environment.container_id,
        second.record.environment.container_id
    );
}

#[test]
fn patch_candidate_is_snapshotted_in_the_record() {
    let fixture = TaskFixture::new();
    let patch = fixture.write_patch("applicable.patch", APPLICABLE_PATCH);
    let outcome = grading::grade(
        &fixture.patch_request(&patch),
        &fake_runner(&fixture.commit, &results_all_pass()),
    )
    .expect("patch grade");
    assert_written(&outcome);

    let candidate = outcome.record.candidate.as_ref().expect("candidate");
    assert_eq!(candidate.kind, CandidateKind::Patch);
    assert_eq!(
        candidate.bytes,
        Some(fs::metadata(&patch).expect("patch metadata").len())
    );
    let snapshot = outcome.record_dir.join(
        outcome
            .record
            .artifacts
            .patch
            .clone()
            .expect("patch artifact"),
    );
    assert_eq!(
        fs::read_to_string(snapshot).expect("candidate snapshot"),
        APPLICABLE_PATCH
    );
    assert_eq!(
        candidate.sha256.as_deref(),
        Some(rpatchtrial::digest::sha256_digest(APPLICABLE_PATCH.as_bytes()).as_str())
    );
}

#[test]
fn result_alignment_reports_contract_codes() {
    let fixture = TaskFixture::new();
    let expected = task::load_task(&fixture.task_file)
        .expect("valid task")
        .task
        .expected_checks;

    let parsed = grading::parse_results(b"not json\n");
    assert!(parsed.rows.is_empty());
    assert_eq!(
        parsed
            .failure
            .as_ref()
            .map(|error| (error.stage, error.code)),
        Some((Stage::GradingIncomplete, Some(ErrorCode::MalformedResult)))
    );

    let parsed = grading::parse_results(b"");
    assert!(parsed.rows.is_empty());
    assert_eq!(parsed.failure, None);

    let raw = grading::parse_results(results_all_pass().as_bytes());
    assert_eq!(raw.rows.len(), 3);
    let alignment = grading::align_results(&expected, &raw.rows);
    assert_eq!(alignment.failure, None);
    assert_eq!(alignment.checks.len(), 3);

    let duplicate = vec![
        raw.rows[0].clone(),
        raw.rows[1].clone(),
        raw.rows[2].clone(),
        raw.rows[0].clone(),
    ];
    assert_eq!(
        grading::align_results(&expected, &duplicate)
            .failure
            .as_ref()
            .and_then(|error| error.code),
        Some(ErrorCode::DuplicateCheck)
    );

    let mut unknown = raw.rows.clone();
    unknown.push(grading::RawCheckResult {
        id: "extra-check".to_string(),
        status: Some(CheckStatus::Pass),
        detail: None,
    });
    assert_eq!(
        grading::align_results(&expected, &unknown)
            .failure
            .as_ref()
            .and_then(|error| error.code),
        Some(ErrorCode::UnknownCheck)
    );

    let mut bad_status = raw.rows.clone();
    bad_status[1].status = None;
    assert_eq!(
        grading::align_results(&expected, &bad_status)
            .failure
            .as_ref()
            .and_then(|error| error.code),
        Some(ErrorCode::MalformedResult)
    );

    let reordered = vec![
        raw.rows[1].clone(),
        raw.rows[0].clone(),
        raw.rows[2].clone(),
    ];
    assert_eq!(
        grading::align_results(&expected, &reordered)
            .failure
            .as_ref()
            .and_then(|error| error.code),
        Some(ErrorCode::CheckOrderMismatch)
    );
}

/// Wraps [`FakeRunner`] and runs a one-shot mutation when the container starts,
/// i.e. after the task, patch and materials were read and staged but before
/// anything is copied into the container.
struct MutatingRunner {
    inner: FakeRunner,
    mutate: std::cell::RefCell<Option<Box<dyn FnOnce()>>>,
}

impl MutatingRunner {
    fn new(inner: FakeRunner, mutate: impl FnOnce() + 'static) -> Self {
        Self {
            inner,
            mutate: std::cell::RefCell::new(Some(Box::new(mutate))),
        }
    }
}

impl ContainerRunner for MutatingRunner {
    fn inspect_image(&self, reference: &str) -> std::result::Result<ImageInspect, CommandFailure> {
        self.inner.inspect_image(reference)
    }

    fn environment(&self) -> DockerEnvironment {
        self.inner.environment()
    }

    fn start(&self, spec: &ContainerSpec) -> std::result::Result<ContainerId, CommandFailure> {
        if let Some(mutate) = self.mutate.borrow_mut().take() {
            mutate();
        }
        self.inner.start(spec)
    }

    fn probe_workspace(
        &self,
        container: &ContainerId,
    ) -> std::result::Result<ProbeReport, CommandFailure> {
        self.inner.probe_workspace(container)
    }

    fn materials_write_denied(
        &self,
        container: &ContainerId,
        root: &str,
    ) -> std::result::Result<bool, CommandFailure> {
        self.inner.materials_write_denied(container, root)
    }

    fn copy_in(
        &self,
        container: &ContainerId,
        host: &Path,
        dest: &str,
    ) -> std::result::Result<(), CommandFailure> {
        self.inner.copy_in(container, host, dest)
    }

    fn exec(
        &self,
        container: &ContainerId,
        command: &[String],
        timeout: Duration,
    ) -> std::result::Result<ExecOutput, CommandFailure> {
        self.inner.exec(container, command, timeout)
    }

    fn exec_as_root(
        &self,
        container: &ContainerId,
        command: &[String],
        timeout: Duration,
    ) -> std::result::Result<ExecOutput, CommandFailure> {
        self.inner.exec_as_root(container, command, timeout)
    }

    fn read_file(
        &self,
        container: &ContainerId,
        path: &str,
    ) -> std::result::Result<Vec<u8>, CommandFailure> {
        self.inner.read_file(container, path)
    }

    fn remove(&self, container: &ContainerId) -> std::result::Result<(), CommandFailure> {
        self.inner.remove(container)
    }
}

/// Recomputes the documented materials digest from what the container
/// received, independent of the staging directory that produced it.
fn materials_digest_from_copies(copies: &[CopyInCall]) -> String {
    let mut files: Vec<(String, &[u8])> = copies
        .iter()
        .filter_map(|copy| {
            let relative = copy.dest.strip_prefix("/grading/")?;
            if relative == "baseline.bundle" || relative == "candidate.patch" {
                return None;
            }
            copy.bytes
                .as_deref()
                .map(|bytes| (relative.to_string(), bytes))
        })
        .collect();
    files.sort_by(|left, right| left.0.cmp(&right.0));
    let mut input = String::new();
    for (relative, bytes) in files {
        input.push_str(&format!(
            "{relative}\0{}\0{}\n",
            bytes.len(),
            digest::sha256_hex(bytes)
        ));
    }
    digest::sha256_digest(input.as_bytes())
}

#[test]
fn staged_inputs_are_the_bytes_that_are_verified_and_copied() {
    let fixture = TaskFixture::new();
    let patch = fixture.write_patch("applicable.patch", APPLICABLE_PATCH);
    let task_bytes = fs::read(&fixture.task_file).expect("task bytes");
    let material = fixture.materials.join("run_checks.py");
    let material_bytes = fs::read(&material).expect("material bytes");
    let expected_task = task::load_task(&fixture.task_file)
        .expect("valid task")
        .task;

    // Rewrite every user path while the container is being created: the
    // verified and copied bytes must not move with them.
    let runner = MutatingRunner::new(fake_runner(&fixture.commit, &results_all_pass()), {
        let task_file = fixture.task_file.clone();
        let patch = patch.clone();
        let material = material.clone();
        move || {
            fs::write(&task_file, "{\"taskId\":\"rewritten\"}\n").expect("rewrite task");
            fs::write(&patch, "diff --git a/README b/README\n").expect("rewrite patch");
            fs::write(&material, "print('tampered')\n").expect("rewrite material");
        }
    });

    let outcome = grading::grade(&fixture.patch_request(&patch), &runner)
        .expect("a concurrent rewrite must not change the graded inputs");
    assert_written(&outcome);
    assert_eq!(outcome.record.outcome, Outcome::Passed);
    assert_eq!(outcome.record.validate_against_task(&expected_task), Ok(()));

    let source = outcome.record.task_source.as_ref().expect("taskSource");
    assert_eq!(
        source.digest.as_deref(),
        Some(digest::sha256_digest(&task_bytes).as_str()),
        "taskSource.digest must cover the bytes that were parsed"
    );
    let snapshot = fs::read(outcome.record_dir.join("task.json")).expect("task snapshot");
    assert_eq!(
        snapshot, task_bytes,
        "the record snapshot must be the parsed bytes, not a second read"
    );

    let candidate = outcome.record.candidate.as_ref().expect("candidate");
    let expected_patch_digest = digest::sha256_digest(APPLICABLE_PATCH.as_bytes());
    assert_eq!(
        candidate.sha256.as_deref(),
        Some(expected_patch_digest.as_str())
    );

    let copies = runner.inner.copied_inputs();
    let patch_copy = copies
        .iter()
        .find(|copy| copy.dest == "/inputs/candidate.patch")
        .expect("the candidate patch must be copied");
    assert_ne!(
        patch_copy.host, patch,
        "the container must copy the staged patch, not the user path"
    );
    assert!(!patch_copy.is_dir);
    assert_eq!(
        patch_copy.bytes.as_deref(),
        Some(APPLICABLE_PATCH.as_bytes()),
        "the copied patch must be the verified bytes"
    );

    let material_copy = copies
        .iter()
        .find(|copy| copy.dest == "/grading/run_checks.py")
        .expect("the grading materials must be copied");
    assert_ne!(
        material_copy.host, material,
        "the container must copy the staged materials, not the live directory"
    );
    assert_eq!(
        material_copy.bytes.as_deref(),
        Some(material_bytes.as_slice()),
        "the copied materials must be the verified bytes"
    );
    assert_eq!(
        materials_digest_from_copies(&copies),
        outcome
            .record
            .task
            .as_ref()
            .expect("task snapshot")
            .tests_digest,
        "the copied materials must hash to the recorded testsDigest"
    );

    let staging = patch_copy
        .host
        .parent()
        .expect("the staged patch has a parent");
    assert!(
        copies
            .iter()
            .filter(|copy| copy.dest.starts_with("/grading/"))
            .all(|copy| copy.host.starts_with(staging)),
        "every copied input must come from the same staging directory"
    );
}

#[test]
fn materials_cannot_overwrite_the_transported_artifacts() {
    let fixture = TaskFixture::new();
    // Materials that share a name with the transport inputs must land on a
    // different container path, otherwise the later copy would silently
    // replace bytes whose digest was already verified.
    fs::write(fixture.materials.join("candidate.patch"), b"material copy")
        .expect("material candidate.patch");
    fs::write(
        fixture.materials.join("baseline.bundle"),
        b"material bundle",
    )
    .expect("material baseline.bundle");
    fixture.write_task_json(&fixture.task_value());
    let patch = fixture.write_patch("applicable.patch", APPLICABLE_PATCH);
    let runner = fake_runner(&fixture.commit, &results_all_pass());

    let outcome = grading::grade(&fixture.patch_request(&patch), &runner)
        .expect("a grade with colliding materials names still writes a record");
    assert_written(&outcome);
    assert_eq!(outcome.record.outcome, Outcome::Passed);

    let copies = runner.copied_inputs();
    let transport: Vec<&str> = copies
        .iter()
        .filter(|copy| copy.dest.starts_with("/inputs/"))
        .map(|copy| copy.dest.as_str())
        .collect();
    assert_eq!(
        transport,
        vec!["/inputs/baseline.bundle", "/inputs/candidate.patch"],
        "transport inputs must live outside the materials root"
    );
    let material_patch = copies
        .iter()
        .find(|copy| copy.dest == "/grading/candidate.patch")
        .expect("the material keeps its own /grading path");
    assert_eq!(
        material_patch.bytes.as_deref(),
        Some(b"material copy".as_slice()),
        "the material copy must keep the material bytes"
    );
    let transported_patch = copies
        .iter()
        .find(|copy| copy.dest == "/inputs/candidate.patch")
        .expect("the candidate patch is transported separately");
    assert_eq!(
        transported_patch.bytes.as_deref(),
        Some(APPLICABLE_PATCH.as_bytes())
    );
}

#[test]
fn unstageable_materials_are_task_input_materials_missing() {
    let fixture = TaskFixture::new();
    fs::remove_dir_all(&fixture.materials).expect("remove materials");
    let runner = fake_runner(&fixture.commit, "");

    let outcome = grading::grade(&fixture.baseline_request(), &runner)
        .expect("a missing materials directory writes a record");
    assert_written(&outcome);
    assert_eq!(
        stage_of(&outcome),
        (Some(Stage::TaskInput), Some(ErrorCode::MaterialsMissing), 2)
    );
    assert!(unexecuted(&outcome.record));
    assert_eq!(outcome.record.cleanup, Cleanup::not_attempted());
    assert_eq!(outcome.record.environment.container_id, None);
    assert_eq!(outcome.record.environment.image_id, None);
    assert!(runner.copied_inputs().is_empty());
}

#[test]
fn record_lock_conflict_writes_an_internal_record() {
    let fixture = TaskFixture::new();
    let records = fixture.records_dir();
    fs::create_dir_all(&records).expect("records dir");
    fs::write(records.join(".lock"), "pid=1\n").expect("lock file");

    let outcome = grading::grade(&fixture.baseline_request(), &FakeRunner::ready())
        .expect("a locked records directory is recorded as an internal error");
    assert_written(&outcome);
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(
        stage_of(&outcome),
        (
            Some(Stage::Internal),
            Some(ErrorCode::RecordLockConflict),
            2
        )
    );
    assert_eq!(outcome.record.outcome, Outcome::Error);
    assert!(outcome.record.task.is_none());
    assert!(outcome.record.candidate.is_none());
    assert!(outcome.record.checks.is_empty());
    assert_eq!(outcome.record.cleanup, Cleanup::not_attempted());
    assert_eq!(outcome.record.config.timeout_seconds, None);
    assert_eq!(outcome.record.environment.container_id, None);
    assert_eq!(outcome.record.environment.image_id, None);
    assert_eq!(outcome.record.environment.docker_context, None);
}

#[test]
fn unwritable_record_directory_is_not_reported_as_a_record() {
    let fixture = TaskFixture::new();
    let blocker = fixture.root.join("blocked-records");
    fs::write(&blocker, "not a directory").expect("blocker file");
    let mut request = fixture.baseline_request();
    request.records_dir = blocker;

    let error = grading::grade(&request, &FakeRunner::ready())
        .expect_err("an unwritable records directory is fatal");
    assert_eq!(
        (error.stage, error.code),
        (Stage::Internal, Some(ErrorCode::Internal))
    );
    assert!(
        !Path::new(&request.records_dir).is_dir(),
        "the blocker must stay a file"
    );
}
