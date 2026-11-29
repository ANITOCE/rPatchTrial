//! T009: container deadlines, readiness/materials probes, cleanup facts,
//! Docker CLI argument shape and stage records written after timeouts.

use std::time::Duration;

use rpatchtrial::docker::{
    self, CleanupResult, CommandFailure, ContainerId, ContainerRunner, ContainerSpec, FakeExec,
    FakeFailure, FakeRunner, ImageInspect, TimeoutPhase,
};
use rpatchtrial::error::{ErrorCode, Stage};
use rpatchtrial::record::{
    self, Artifacts, Candidate, CheckResult, Cleanup, Config, EnvironmentFacts, GradeRecord,
    Outcome, RecordError, RecordKind, TaskSnapshot, TaskSource, Timing,
};
use rpatchtrial::task::CheckKind;
use tempfile::TempDir;

const TS: &str = "2026-11-25T01:02:03Z";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn digest(hex_char: char) -> String {
    format!("sha256:{}", hex_char.to_string().repeat(64))
}

fn abs(name: &str) -> String {
    std::env::temp_dir()
        .join(name)
        .to_string_lossy()
        .into_owned()
}

fn record_id(index: usize) -> String {
    format!("20261125T010203Z-shipping-threshold-a1b2{index:02x}")
}

fn snapshot() -> TaskSnapshot {
    TaskSnapshot {
        task_id: "shipping-threshold".to_string(),
        task_version: "1.0.0".to_string(),
        baseline_commit: COMMIT.to_string(),
        image_reference: "rust:1.91.1".to_string(),
        image_digest: digest('a'),
        image_platform: "linux/amd64".to_string(),
        tests_digest: digest('b'),
    }
}

fn environment_record(index: usize) -> GradeRecord {
    GradeRecord {
        schema_version: 1,
        record_id: record_id(index),
        kind: RecordKind::Grade,
        created_at: TS.to_string(),
        task_source: Some(TaskSource {
            file: abs("task.json"),
            base_dir: abs("base"),
            digest: Some(digest('f')),
        }),
        task: Some(snapshot()),
        candidate: Some(Candidate::baseline()),
        outcome: Outcome::Error,
        stage: Some(Stage::Environment),
        checks: vec![CheckResult::not_executed("goal-5000", CheckKind::Goal)],
        error: Some(RecordError {
            stage: Stage::Environment,
            code: Some(ErrorCode::ContainerStartFailed),
            message: "docker run failed".to_string(),
        }),
        timing: Timing::between(TS, TS, 0),
        environment: EnvironmentFacts::host_only(),
        config: Config::seconds(600),
        cleanup: Cleanup::not_attempted(),
        artifacts: Artifacts::at("."),
        warnings: Vec::new(),
        parent_record_id: None,
    }
}

fn incomplete_record(index: usize) -> GradeRecord {
    let mut record = environment_record(index);
    record.stage = Some(Stage::GradingIncomplete);
    record.checks = Vec::new();
    record.error = Some(RecordError {
        stage: Stage::GradingIncomplete,
        code: Some(ErrorCode::ResultReadTimeout),
        message: "results could not be read within 10s".to_string(),
    });
    record
}

#[test]
fn timeout_budgets_match_contract() {
    assert_eq!(
        docker::timeout_for(TimeoutPhase::Start),
        Duration::from_secs(10)
    );
    assert_eq!(
        docker::timeout_for(TimeoutPhase::Readiness),
        Duration::from_secs(10)
    );
    assert_eq!(
        docker::timeout_for(TimeoutPhase::Copy),
        Duration::from_secs(30)
    );
    assert_eq!(
        docker::timeout_for(TimeoutPhase::Permission),
        Duration::from_secs(10)
    );
    assert_eq!(
        docker::timeout_for(TimeoutPhase::ResultRead),
        Duration::from_secs(10)
    );
    assert_eq!(
        docker::timeout_for(TimeoutPhase::Cleanup),
        Duration::from_secs(10)
    );

    assert_eq!(docker::grading_timeout(600, None), Duration::from_secs(600));
    assert_eq!(
        docker::grading_timeout(600, Some(42)),
        Duration::from_secs(42),
        "--timeout must override the task deadline"
    );
}

#[test]
fn image_inspect_is_parsed_into_id_digest_and_platform() {
    let id = format!("sha256:{}", "1".repeat(64));
    let repo_digest = format!("rust@sha256:{}", "2".repeat(64));
    let output = format!("{id} [\"{repo_digest}\"] linux/amd64");

    let parsed = docker::parse_image_inspect(&output).ok();
    assert_eq!(
        parsed,
        Some(ImageInspect {
            id: id.clone(),
            repo_digests: vec![repo_digest],
            platform: "linux/amd64".to_string(),
        })
    );
    assert_eq!(
        parsed.as_ref().and_then(ImageInspect::digest),
        Some(digest('2'))
    );
    assert_eq!(
        parsed.as_ref().map(|image| image.verify_platform().is_ok()),
        Some(true)
    );
    assert!(
        docker::parse_image_inspect("not an inspect line").is_err(),
        "unparseable inspect output must fail"
    );
}

#[test]
fn image_platform_mismatch_is_an_environment_error() {
    let image = ImageInspect {
        id: digest('1'),
        repo_digests: vec![format!("rust@{}", digest('2'))],
        platform: "linux/arm64".to_string(),
    };
    assert_eq!(
        image
            .verify_platform()
            .err()
            .map(|error| (error.stage, error.code)),
        Some((Stage::Environment, Some(ErrorCode::ImagePlatformMismatch)))
    );
}

#[test]
fn run_args_use_never_pull_and_fixed_platform() {
    let args = docker::run_args(&ContainerSpec::new("rust:1.91.1"));
    assert_eq!(args.first().map(String::as_str), Some("run"));
    assert!(
        args.iter().any(|arg| arg == "--pull=never"),
        "docker run must not pull"
    );
    let platform = args.iter().position(|arg| arg == "--platform");
    assert_eq!(
        platform
            .and_then(|index| args.get(index + 1))
            .map(String::as_str),
        Some("linux/amd64")
    );
    assert_eq!(args.last().map(String::as_str), Some("rust:1.91.1"));
}

#[test]
fn fake_runner_reports_readiness() {
    let container = ContainerId("fake".to_string());
    let deadline = Duration::from_millis(50);

    assert_eq!(
        docker::wait_ready(&FakeRunner::ready(), &container, deadline).map(|report| report.ready()),
        Ok(true)
    );
    assert_eq!(
        docker::wait_ready(&FakeRunner::not_ready(), &container, deadline)
            .err()
            .map(|error| (error.stage, error.code)),
        Some((Stage::Environment, Some(ErrorCode::ReadinessTimeout)))
    );
    assert_eq!(
        docker::wait_ready(&FakeRunner::not_writable(), &container, deadline)
            .err()
            .map(|error| (error.stage, error.code)),
        Some((Stage::Environment, Some(ErrorCode::ReadinessTimeout)))
    );
    assert_eq!(
        docker::wait_ready(
            &FakeRunner::failing(FakeFailure::Readiness),
            &container,
            deadline
        )
        .err()
        .map(|error| (error.stage, error.code)),
        Some((Stage::Environment, Some(ErrorCode::ReadinessTimeout)))
    );
}

#[test]
fn fake_runner_verifies_materials_are_read_only() {
    let container = ContainerId("fake".to_string());

    assert_eq!(
        docker::verify_materials_readonly(&FakeRunner::ready(), &container),
        Ok(())
    );
    assert_eq!(
        docker::verify_materials_readonly(&FakeRunner::materials_writable(), &container)
            .err()
            .map(|error| (error.stage, error.code)),
        Some((Stage::Environment, Some(ErrorCode::MaterialsNotReadonly)))
    );
    assert_eq!(
        docker::verify_materials_readonly(
            &FakeRunner::failing(FakeFailure::Permission),
            &container
        )
        .err()
        .map(|error| (error.stage, error.code)),
        Some((Stage::Environment, Some(ErrorCode::MaterialsNotReadonly)))
    );
}

#[test]
fn materials_probe_script_reports_tool_errors() {
    let script = docker::materials_probe_script("/grading");

    assert!(
        script.contains("found=$(find /grading -writable -print -quit 2>/dev/null) || exit 3"),
        "find must run unpiped so its own failure can be reported: {script}"
    );
    assert!(
        !script.contains("| grep"),
        "a grep pipeline hides a find failure behind grep's status: {script}"
    );
    assert!(
        script.contains("[ -n \"$found\" ] && exit 0"),
        "only a non-empty find result is a breach: {script}"
    );
    assert!(
        script.contains("exit 2"),
        "a missing materials root keeps its own status: {script}"
    );
    assert!(
        script.trim_end().ends_with("exit 1"),
        "a complete probe without a writable path denies writes: {script}"
    );
}

#[test]
fn materials_probe_status_mapping_fails_closed() {
    assert_eq!(docker::map_materials_probe_status(Some(0)), Ok(false));
    assert_eq!(docker::map_materials_probe_status(Some(1)), Ok(true));

    for status in [Some(2), Some(3)] {
        let error = docker::map_materials_probe_status(status).err();
        assert_eq!(
            error.as_ref().map(|error| (error.stage, error.code)),
            Some((Stage::Environment, Some(ErrorCode::MaterialsNotReadonly))),
            "{status:?} must fail closed"
        );
        assert_eq!(
            error.map(|error| error.message.contains("could not complete")),
            Some(true),
            "{status:?} must name the incomplete probe"
        );
    }

    for status in [None, Some(7), Some(125)] {
        let error = docker::map_materials_probe_status(status).err();
        assert_eq!(
            error.as_ref().map(|error| (error.stage, error.code)),
            Some((Stage::Environment, Some(ErrorCode::MaterialsNotReadonly))),
            "{status:?} must keep the infrastructure failure path"
        );
    }
}

#[test]
fn seal_materials_runs_chmod_recursively_and_maps_failures() {
    let container = ContainerId("fake".to_string());

    assert_eq!(
        docker::seal_materials(&FakeRunner::ready(), &container),
        Ok(())
    );

    let failing = FakeRunner::ready().with_exec(FakeExec::status("chmod -R a-w", 1));
    assert_eq!(
        docker::seal_materials(&failing, &container)
            .err()
            .map(|error| (error.stage, error.code)),
        Some((Stage::Environment, Some(ErrorCode::MaterialsNotReadonly)))
    );

    let timed_out = FakeRunner::ready().with_exec(FakeExec::timed_out("chmod -R a-w"));
    assert_eq!(
        docker::seal_materials(&timed_out, &container)
            .err()
            .map(|error| (error.stage, error.code)),
        Some((Stage::Environment, Some(ErrorCode::MaterialsNotReadonly)))
    );
}

#[test]
fn failures_map_to_contract_stages() {
    let failures = [
        CommandFailure::TimedOut,
        CommandFailure::Failed {
            status: Some(1),
            stderr: "boom".to_string(),
        },
        CommandFailure::Missing("docker".to_string()),
    ];

    for failure in failures {
        let mappings = [
            (
                docker::start_error(failure.clone()),
                Stage::Environment,
                ErrorCode::ContainerStartFailed,
            ),
            (
                docker::readiness_error(failure.clone()),
                Stage::Environment,
                ErrorCode::ReadinessTimeout,
            ),
            (
                docker::copy_error(failure.clone()),
                Stage::Environment,
                ErrorCode::MaterialsCopyFailed,
            ),
            (
                docker::permission_error(failure.clone()),
                Stage::Environment,
                ErrorCode::MaterialsNotReadonly,
            ),
            (
                docker::result_read_error(failure.clone()),
                Stage::GradingIncomplete,
                ErrorCode::ResultReadTimeout,
            ),
            (
                docker::inspect_error(failure.clone()),
                Stage::Environment,
                ErrorCode::ImageUnavailable,
            ),
        ];
        for (error, stage, code) in mappings {
            assert_eq!(
                (error.stage, error.code),
                (stage, Some(code)),
                "unexpected mapping for {stage:?}"
            );
        }
    }
}

#[test]
fn cleanup_result_mapping_and_warnings() {
    let removed = CleanupResult::from_remove(Ok(()));
    assert!(removed.attempted);
    assert_eq!(removed.container_removed, Some(true));

    let failed = CleanupResult::from_remove(Err(CommandFailure::TimedOut));
    assert!(failed.attempted);
    assert_eq!(failed.container_removed, Some(false));
    assert_eq!(
        failed.message.as_deref().map(str::is_empty),
        Some(false),
        "a failed removal must explain itself"
    );

    let mut record = environment_record(5);
    record.warnings.clear();
    let stage_before = record.stage;
    docker::apply_cleanup(&mut record, &failed);
    assert_eq!(record.cleanup, failed.to_record());
    assert_eq!(
        record.stage, stage_before,
        "cleanup must not change the stage"
    );
    assert_eq!(
        record.warnings.len(),
        1,
        "removal failure must add a warning"
    );
    assert_eq!(record.validate(), Ok(()));

    let mut untouched = environment_record(6);
    docker::apply_cleanup(&mut untouched, &CleanupResult::not_attempted());
    assert_eq!(untouched.cleanup, Cleanup::not_attempted());
    assert!(untouched.warnings.is_empty());
}

#[test]
fn timeouts_still_produce_writable_stage_records() {
    let temp = TempDir::new().expect("tempdir");
    let cases = [
        (docker::start_error(CommandFailure::TimedOut), false),
        (docker::readiness_error(CommandFailure::TimedOut), true),
        (docker::copy_error(CommandFailure::TimedOut), true),
        (docker::permission_error(CommandFailure::TimedOut), true),
        (docker::result_read_error(CommandFailure::TimedOut), true),
    ];

    for (index, (error, container_started)) in cases.into_iter().enumerate() {
        let cleanup = if container_started {
            CleanupResult::removed()
        } else {
            CleanupResult::not_attempted()
        };
        let mut record = if error.stage == Stage::GradingIncomplete {
            incomplete_record(index)
        } else {
            environment_record(index)
        };
        record.outcome = Outcome::Error;
        record.stage = Some(error.stage);
        record.error = Some(RecordError {
            stage: error.stage,
            code: error.code,
            message: error.message.clone(),
        });
        docker::apply_cleanup(&mut record, &cleanup);

        assert_eq!(
            record.validate(),
            Ok(()),
            "timeout record for {:?} must stay valid",
            error.stage
        );
        let dir = record::record_dir(temp.path(), &record.record_id);
        assert_eq!(
            record::write_record(&dir, &record),
            Ok(()),
            "timeout record for {:?} must be written",
            error.stage
        );
        assert_eq!(
            record::read_record(&dir).ok(),
            Some(record),
            "timeout record for {:?} must round-trip",
            error.stage
        );
    }
}

#[test]
fn materials_probe_distinguishes_missing_tools_from_a_denied_write() {
    let script = docker::materials_probe_script("/grading");

    assert!(
        script.contains("command -v touch >/dev/null 2>&1 || exit 3"),
        "a missing touch must not be read as a denied write: {script}"
    );
    assert!(
        script.contains("command -v find >/dev/null 2>&1 || exit 3"),
        "a missing find must not be read as a denied write: {script}"
    );
    assert!(
        script.find("command -v touch").unwrap()
            < script.find("touch /grading/.write-probe").unwrap(),
        "touch must be probed before it is used: {script}"
    );
}

#[test]
fn materials_probe_tool_error_is_never_a_pass() {
    let error = docker::map_materials_probe_status(Some(docker::MATERIALS_PROBE_TOOL_ERROR))
        .expect_err("a probe that could not run is an error");
    assert_eq!(error.stage, Stage::Environment);
    assert_eq!(error.code, Some(ErrorCode::MaterialsNotReadonly));
    assert_eq!(
        docker::map_materials_probe_status(Some(docker::MATERIALS_PROBE_WRITE_DENIED)),
        Ok(true)
    );
    assert_eq!(
        docker::map_materials_probe_status(Some(docker::MATERIALS_PROBE_WRITABLE)),
        Ok(false)
    );
}

#[test]
fn fake_write_file_records_bytes_and_succeeds() {
    let runner = FakeRunner::ready();
    runner
        .write_file(
            &ContainerId("c1".into()),
            "/workspace/repo/notes.txt",
            b"hello",
            Duration::from_secs(5),
        )
        .expect("fake write succeeds");
    let writes = runner.written_files();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].path, "/workspace/repo/notes.txt");
    assert_eq!(writes[0].contents, b"hello");
}

#[test]
fn fake_write_file_failures_map_to_stable_codes() {
    let verify = FakeRunner::ready().with_write_failure(docker::WriteFileFailure::VerifyFailed {
        expected: digest('a'),
        actual: digest('b'),
    });
    assert!(matches!(
        verify.write_file(
            &ContainerId("c1".into()),
            "/workspace/repo/a",
            b"x",
            Duration::from_secs(5),
        ),
        Err(docker::WriteFileFailure::VerifyFailed { .. })
    ));

    let outside = FakeRunner::ready().with_write_failure(
        docker::WriteFileFailure::PathOutsideWorkspace("escaped".to_string()),
    );
    assert!(matches!(
        outside.write_file(
            &ContainerId("c1".into()),
            "/workspace/repo/a",
            b"x",
            Duration::from_secs(5),
        ),
        Err(docker::WriteFileFailure::PathOutsideWorkspace(_))
    ));

    let environment = FakeRunner::ready().with_write_failure(
        docker::WriteFileFailure::Environment("no shell".to_string()),
    );
    assert!(matches!(
        environment.write_file(
            &ContainerId("c1".into()),
            "/workspace/repo/a",
            b"x",
            Duration::from_secs(5),
        ),
        Err(docker::WriteFileFailure::Environment(_))
    ));
}

#[test]
fn write_file_exec_shape_uses_runtime_user_stdin_and_sha256sum() {
    let args = docker::write_file_exec_args("ctr", "/workspace/repo/a.txt");
    assert_eq!(args[0], "exec");
    assert_eq!(args[1], "-i");
    assert_eq!(args[2], "-u");
    assert_eq!(args[3], docker::RUNTIME_USER);
    assert_eq!(args[4], "ctr");
    let joined = args.join(" ");
    assert!(joined.contains("sha256sum"), "{joined}");
    assert!(joined.contains("cat >"), "{joined}");
    assert!(joined.contains("umask 022"), "{joined}");
    assert!(!joined.contains("chown"), "{joined}");

    let realpath = docker::realpath_command("/workspace/repo/a.txt").join(" ");
    assert!(realpath.contains("realpath -m"), "{realpath}");
    assert!(realpath.contains("/workspace/repo/a.txt"), "{realpath}");
}

#[test]
fn cleanup_verification_requires_an_explicit_missing_answer() {
    let removed = FakeRunner::ready();
    assert_eq!(
        removed.container_exists(&ContainerId("c1".into())),
        Ok(false)
    );

    let present = FakeRunner::ready().with_container_present_after_remove();
    assert_eq!(
        present.container_exists(&ContainerId("c1".into())),
        Ok(true)
    );

    let unknown = FakeRunner::failing(FakeFailure::Cleanup);
    assert!(unknown.container_exists(&ContainerId("c1".into())).is_err());
}

#[test]
fn once_exec_replies_are_consumed_in_order() {
    let runner = FakeRunner::ready()
        .with_exec(FakeExec::stdout_once("rev-parse HEAD", "old\n"))
        .with_exec(FakeExec::stdout_once("rev-parse HEAD", "new\n"));
    let container = ContainerId("c1".into());
    let command = vec!["sh".into(), "-c".into(), "git rev-parse HEAD".into()];
    assert_eq!(
        runner
            .exec(&container, &command, Duration::from_secs(1))
            .unwrap()
            .stdout,
        "old\n"
    );
    assert_eq!(
        runner
            .exec(&container, &command, Duration::from_secs(1))
            .unwrap()
            .stdout,
        "new\n"
    );
    assert_eq!(
        runner
            .exec(&container, &command, Duration::from_secs(1))
            .unwrap()
            .stdout,
        ""
    );
    assert_eq!(runner.exec_commands().len(), 3);
}
