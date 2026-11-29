use std::fs;
use std::path::{Path, PathBuf};

use rpatchtrial::docker::{FakeExec, FakeFailure, FakeRunner, ImageInspect, PLATFORM_LINUX_AMD64};
use rpatchtrial::error::{ErrorCode, Stage};
use rpatchtrial::run::{run, RunRequest};
use rpatchtrial::run_record::{AbsentReason, EndReason, Exhausted, RegradableReason};
use serde_json::Value;
use tempfile::TempDir;

const TASK: &str = "tasks/shipping-threshold/task.json";
const CONFIG: &str = "tasks/shipping-threshold/run-config.example.json";
const BUDGET3: &str = "tasks/shipping-threshold/fixtures/run-config.budget3.json";
const WALL1: &str = "tasks/shipping-threshold/fixtures/run-config.wallclock1.json";
const NO_TEST_COMMAND: &str =
    "tasks/shipping-threshold/fixtures/run-config.missing-test-command.json";
const FIX: &str = "tasks/shipping-threshold/fixtures/agent-scripts/fix-and-commit.json";
const NO_COMMIT: &str = "tasks/shipping-threshold/fixtures/agent-scripts/no-commit.json";
const BUDGET_SCRIPT: &str = "tasks/shipping-threshold/fixtures/agent-scripts/budget-exhausted.json";
const SLOW: &str = "tasks/shipping-threshold/fixtures/agent-scripts/slow.json";
const ISOLATION_FIRST: &str =
    "tasks/shipping-threshold/fixtures/agent-scripts/isolation-first.json";
const ISOLATION_SECOND: &str =
    "tasks/shipping-threshold/fixtures/agent-scripts/isolation-second.json";
const SENTINEL: &str = "rpt-isolation-marker-7f3a9c";

const PRE: &str = "c1ee7f8237998c7008d629ca991e26b7b22b71b5";
const POST: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn path(relative: &str) -> PathBuf {
    std::env::current_dir().unwrap().join(relative)
}

fn task_image() -> ImageInspect {
    ImageInspect {
        id: format!("sha256:{}", "8".repeat(64)),
        repo_digests: vec![
            "rust@sha256:867f1d1162913c401378a8504fb17fe2032c760dc316448766f150a130204aad"
                .to_string(),
        ],
        platform: PLATFORM_LINUX_AMD64.to_string(),
    }
}

fn results_all_pass() -> Vec<u8> {
    let mut text = String::new();
    for id in ["goal-5000", "regression-4999", "regression-5001"] {
        text.push_str(&format!(
            "{{\"id\":\"{id}\",\"status\":\"pass\",\"detail\":null}}\n"
        ));
    }
    text.into_bytes()
}

fn patch() -> Vec<u8> {
    fs::read(path("tasks/shipping-threshold/patches/reference.patch")).expect("reference patch")
}

fn base_runner(post_head: Option<&str>) -> FakeRunner {
    base_runner_custom(post_head, Some(&patch()), 0)
}

fn base_runner_custom(
    post_head: Option<&str>,
    diff: Option<&[u8]>,
    apply_status: i32,
) -> FakeRunner {
    let mut runner = FakeRunner::ready()
        .with_image(task_image())
        .with_result_bytes(results_all_pass())
        .with_exec(FakeExec::success("for c in"))
        .with_exec(FakeExec::status("problem.md 65537", 3))
        .with_exec(FakeExec::stdout(
            "/workspace/repo/shipping.py 65537",
            fs::read_to_string(path("tasks/shipping-threshold/repo-src/shipping.py"))
                .expect("source"),
        ))
        .with_exec(FakeExec::stdout_once(
            "marker.tmp 65537",
            format!("{SENTINEL}\n"),
        ))
        .with_exec(FakeExec::stdout_once(
            "runcmd",
            "... FAIL: test_exactly_at_threshold_5000_ships_free ...\nFAILED (failures=1)\n",
        ))
        .with_exec(FakeExec::stdout_once(
            "rc:",
            "rc:1:1\ndone:1:1\ntimeout:0\npgid:1:123\n",
        ))
        .with_exec(FakeExec::stdout_once("runcmd", "OK\n"))
        .with_exec(FakeExec::stdout_once(
            "rc:",
            "rc:1:0\ndone:1:0\ntimeout:0\npgid:1:123\n",
        ))
        .with_exec(FakeExec::stdout("stop-probe", "LIVE 0\n"))
        .with_exec(FakeExec::status("if [ -d", 0))
        .with_exec(FakeExec::stdout_once("rev-parse HEAD", format!("{PRE}\n")))
        .with_exec(FakeExec::stdout_once("rev-parse HEAD", format!("{PRE}\n")))
        .with_exec(FakeExec::status("read-tree HEAD", 0))
        .with_exec(FakeExec::status("add -A", 0))
        .with_exec(FakeExec::status("diff --cached --quiet", 1))
        .with_exec(FakeExec::status("commit --no-verify", 0));
    runner = match post_head {
        Some(sha) => runner
            .with_exec(FakeExec::stdout_once("rev-parse HEAD", format!("{sha}\n")))
            .with_exec(FakeExec::status_once("status --porcelain", 0))
            .with_exec(FakeExec::stdout(
                "diff --full-index",
                diff.map(|bytes| String::from_utf8_lossy(bytes).into_owned())
                    .unwrap_or_default(),
            ))
            .with_exec(FakeExec::status("apply", apply_status))
            .with_exec(FakeExec::stdout_once("rev-parse HEAD", format!("{PRE}\n")))
            .with_exec(FakeExec::stdout("status --porcelain", "M  shipping.py\0")),
        None => runner
            .with_exec(FakeExec::timed_out_once("rev-parse HEAD"))
            .with_exec(FakeExec::status_once("status --porcelain", 0)),
    };
    runner
}

fn request(temp: &TempDir, config: &str, script: &str) -> RunRequest {
    RunRequest {
        task_file: path(TASK),
        config_file: path(config),
        records_dir: temp.path().to_path_buf(),
        model_script: Some(path(script)),
    }
}

/// Writes a task file whose three anchors are absolute so a copy outside the
/// repository still validates.
fn absolute_task(temp: &TempDir, problem_bytes: &[u8]) -> PathBuf {
    let problem = temp.path().join("problem.md");
    fs::write(&problem, problem_bytes).unwrap();
    let mut value: Value = serde_json::from_slice(&fs::read(path(TASK)).unwrap()).unwrap();
    value["problemStatement"] = Value::String(problem.to_string_lossy().into_owned());
    value["baseline"]["repository"] = Value::String(
        path("target/sample-repos/shipping-threshold")
            .to_string_lossy()
            .into_owned(),
    );
    value["grading"]["materialsDir"] = Value::String(
        path("tasks/shipping-threshold/grading")
            .to_string_lossy()
            .into_owned(),
    );
    let file = temp.path().join("task.json");
    fs::write(&file, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    file
}

fn assert_verifiable(record: &rpatchtrial::run_record::RunRecord, dir: &Path) {
    record
        .validate()
        .expect("the record satisfies the invariants");
    record
        .verify_dir(dir)
        .expect("the record directory matches the record");
    assert!(
        dir.join("config.json").is_file(),
        "config.json must be written for every record"
    );
}

fn read_record(dir: &Path) -> Value {
    let run_dir = fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .find(|entry| entry.path().join("run.json").is_file())
        .expect("run directory");
    serde_json::from_slice(&fs::read(run_dir.path().join("run.json")).unwrap()).unwrap()
}

#[test]
fn scripted_run_submits_freezes_a_candidate_and_grades() {
    let temp = TempDir::new().unwrap();
    let runner = base_runner(Some(POST));
    let outcome = run(&request(&temp, CONFIG, FIX), &runner).expect("run writes a record");
    assert_eq!(
        outcome.exit_code, 0,
        "{:?} {:?}",
        outcome.record.error, outcome.record.grading
    );
    assert_eq!(outcome.record.end_reason, EndReason::Submitted);
    assert_eq!(outcome.record.submission.commit.as_deref(), Some(POST));
    assert_eq!(outcome.record.candidate.as_ref().unwrap().commit, POST);
    let grading = outcome.record.grading.as_ref().expect("grading");
    assert_eq!(
        grading.outcome,
        rpatchtrial::run_record::GradingOutcome::Passed
    );
    assert!(grading.regradable);
    assert_eq!(grading.checks.len(), 3);
    assert!(grading.checks.iter().all(|check| check.executed));
    assert!(outcome.record.cleanup.verified);
    assert!(outcome.record_dir.join("run.json").is_file());
    assert!(outcome.record_dir.join("task.anchored.json").is_file());
    assert!(outcome.record_dir.join("candidate.patch").is_file());
    assert!(runner
        .copied_inputs()
        .iter()
        .any(|call| call.dest.ends_with("baseline.bundle")));
    let written = read_record(temp.path());
    assert_eq!(written["endReason"], "submitted");
}

#[test]
fn no_commit_ends_without_a_candidate_and_exits_three() {
    let temp = TempDir::new().unwrap();
    let runner = base_runner(Some(POST));
    let outcome = run(&request(&temp, CONFIG, NO_COMMIT), &runner).expect("run");
    assert_eq!(outcome.exit_code, 3);
    assert_eq!(outcome.record.end_reason, EndReason::EndedWithoutCandidate);
    assert_eq!(
        outcome.record.submission.absent_reason,
        Some(AbsentReason::NoCommit)
    );
    assert!(outcome.record.candidate.is_none());
    assert!(outcome.record.grading.is_none());
    assert!(outcome.record.cleanup.verified);
}

#[test]
fn an_unreadable_task_writes_an_honest_input_failure() {
    let temp = TempDir::new().unwrap();
    let runner = FakeRunner::ready();
    let request = RunRequest {
        task_file: temp.path().join("missing-task.json"),
        config_file: path(CONFIG),
        records_dir: temp.path().to_path_buf(),
        model_script: Some(path(FIX)),
    };
    let outcome = run(&request, &runner).expect("input failure writes a record");
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(outcome.record.end_reason, EndReason::InputFailure);
    assert_eq!(
        outcome.record.error.as_ref().map(|error| error.code),
        Some(Some(ErrorCode::TaskUnreadable))
    );
    assert!(outcome.record.task.is_none());
    assert!(outcome.record.task_source.is_none());
    assert!(outcome.record.artifacts.task.is_none());
    assert!(outcome.record.artifacts.task_anchored.is_none());
    assert!(outcome.record.requests.is_empty());
    assert!(outcome.record.tools.is_empty());
    assert!(!outcome.record.cleanup.attempted);
    assert!(!outcome.record.cleanup.verified);
    assert_verifiable(&outcome.record, &outcome.record_dir);
}

#[test]
fn a_readable_task_that_fails_to_parse_still_writes_a_valid_record() {
    let temp = TempDir::new().unwrap();
    let task_file = temp.path().join("malformed-task.json");
    fs::write(&task_file, br#"{"schemaVersion": 1, "taskId": }"#).unwrap();
    let runner = base_runner(Some(POST));
    let request = RunRequest {
        task_file,
        config_file: path(CONFIG),
        records_dir: temp.path().join("records"),
        model_script: Some(path(FIX)),
    };
    let outcome = run(&request, &runner).expect("a malformed task still writes a record");
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(outcome.record.end_reason, EndReason::InputFailure);
    let error = outcome.record.error.as_ref().expect("error");
    assert_eq!(error.stage, Stage::TaskInput);
    assert_ne!(error.code, Some(ErrorCode::Internal));
    assert!(outcome.record.task.is_none());
    assert!(outcome.record.task_source.is_none());
    assert!(outcome.record.artifacts.task.is_none());
    assert!(outcome.record.artifacts.task_anchored.is_none());
    assert!(outcome.record.requests.is_empty());
    assert!(runner.exec_commands().is_empty());
    assert_verifiable(&outcome.record, &outcome.record_dir);
}

#[test]
fn an_invalid_model_script_is_a_usage_error_before_any_work() {
    let temp = TempDir::new().unwrap();
    let script = temp.path().join("bad-script.json");
    fs::write(&script, b"{not json").unwrap();
    let runner = base_runner(Some(POST));
    let records = temp.path().join("records");
    let request = RunRequest {
        task_file: path(TASK),
        config_file: path(CONFIG),
        records_dir: records.clone(),
        model_script: Some(script),
    };
    // CLI contract §2.1: an unusable `--model-script` is a usage error, so no
    // record is written and no container is created. It must be detected
    // before the container starts and checkouts happen.
    let error = run(&request, &runner).expect_err("an invalid script is a usage error");
    assert_eq!(error.stage, Stage::AgentInput);
    assert_eq!(error.code, Some(ErrorCode::RunConfigParse));
    assert!(runner.exec_commands().is_empty());
    assert!(runner.copied_inputs().is_empty());
    assert!(
        !records.exists(),
        "a usage error must not create the records directory"
    );
}

#[test]
fn an_undecodable_problem_statement_fails_before_the_container_starts() {
    let temp = TempDir::new().unwrap();
    let task_file = absolute_task(&temp, &[0x23, 0x20, 0xff, 0xfe, 0x0a]);
    let runner = base_runner(Some(POST));
    let request = RunRequest {
        task_file,
        config_file: path(CONFIG),
        records_dir: temp.path().join("records"),
        model_script: Some(path(FIX)),
    };
    let outcome = run(&request, &runner).expect("an undecodable statement still writes a record");
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(outcome.record.end_reason, EndReason::InputFailure);
    let error = outcome.record.error.as_ref().expect("error");
    assert_eq!(error.stage, Stage::TaskInput);
    assert_eq!(error.code, Some(ErrorCode::AnchorInvalid));
    assert!(outcome.record.environment.container_id.is_none());
    assert!(!outcome.record.cleanup.attempted);
    assert!(runner.exec_commands().is_empty());
    assert_verifiable(&outcome.record, &outcome.record_dir);
}

#[test]
fn request_budget_is_reported_and_never_exceeded() {
    let temp = TempDir::new().unwrap();
    let runner = base_runner(Some(POST));
    let outcome = run(&request(&temp, BUDGET3, BUDGET_SCRIPT), &runner).expect("run");
    assert_eq!(outcome.exit_code, 3);
    assert_eq!(outcome.record.end_reason, EndReason::BudgetExhausted);
    assert_eq!(outcome.record.usage.exhausted, Some(Exhausted::Requests));
    assert_eq!(outcome.record.usage.requests_used, 3);
    assert_eq!(outcome.record.requests.len(), 3);
    assert!(outcome.record.candidate.is_none());
}

#[test]
fn wall_clock_equality_is_budget_exhaustion_with_a_clamped_attempt() {
    let temp = TempDir::new().unwrap();
    let runner = base_runner(Some(POST));
    let outcome = run(&request(&temp, WALL1, SLOW), &runner).expect("run");
    assert_eq!(outcome.exit_code, 3);
    assert_eq!(outcome.record.end_reason, EndReason::BudgetExhausted);
    assert_eq!(outcome.record.usage.exhausted, Some(Exhausted::WallClock));
    assert!(outcome.record.requests.last().unwrap().budget_clamped);
}

#[test]
fn a_missing_test_command_is_a_tool_environment_failure_with_cleanup() {
    let temp = TempDir::new().unwrap();
    let runner = FakeRunner::ready()
        .with_image(task_image())
        .with_exec(FakeExec::success("for c in"))
        .with_exec(FakeExec::status("problem.md 65537", 3))
        .with_exec(FakeExec::stdout(
            "/workspace/repo/shipping.py 65537",
            fs::read_to_string(path("tasks/shipping-threshold/repo-src/shipping.py"))
                .expect("source"),
        ))
        .with_exec(FakeExec::status("runcmd", 0))
        .with_exec(FakeExec::stdout(
            "rc:",
            "rc:1:127\ndone:1:127\ntimeout:0\npgid:1:123\n",
        ))
        .with_exec(FakeExec::stdout("stop-probe", "LIVE 0\n"))
        .with_exec(FakeExec::stdout_once("rev-parse HEAD", format!("{PRE}\n")));
    let outcome = run(&request(&temp, NO_TEST_COMMAND, FIX), &runner).expect("run");
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(outcome.record.end_reason, EndReason::ToolEnvironmentFailure);
    assert_eq!(
        outcome.record.error.as_ref().map(|error| error.stage),
        Some(Stage::ToolEnvironment)
    );
    assert!(outcome.record.tools.len() >= 3);
    assert!(outcome.record.cleanup.attempted);
    assert!(outcome.record.cleanup.verified);
}

#[test]
fn the_run_root_lock_rejects_a_second_run_before_any_work() {
    let temp = TempDir::new().unwrap();
    fs::write(temp.path().join(".run.lock"), "pid=1\n").unwrap();
    let runner = FakeRunner::ready();
    let outcome =
        run(&request(&temp, CONFIG, FIX), &runner).expect("lock conflict writes a record");
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(outcome.record.end_reason, EndReason::InputFailure);
    assert_eq!(
        outcome
            .record
            .error
            .as_ref()
            .map(|error| (error.stage, error.code)),
        Some((Stage::Internal, Some(ErrorCode::RecordLockConflict)))
    );
    assert!(outcome.record.requests.is_empty());
    assert!(outcome.record.tools.is_empty());
    assert!(!outcome.record.cleanup.attempted);
    assert!(runner.copied_inputs().is_empty());
    assert_verifiable(&outcome.record, &outcome.record_dir);
}

#[test]
fn unreadable_post_head_ends_commit_unconfirmed_without_grading() {
    let temp = TempDir::new().unwrap();
    let runner = base_runner(None);
    let outcome = run(&request(&temp, CONFIG, FIX), &runner).expect("run");
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(outcome.record.end_reason, EndReason::InternalError);
    assert_eq!(
        outcome.record.submission.absent_reason,
        Some(AbsentReason::CommitUnconfirmed)
    );
    assert_eq!(
        outcome
            .record
            .error
            .as_ref()
            .map(|error| (error.stage, error.code)),
        Some((Stage::Internal, Some(ErrorCode::CommitUnconfirmed)))
    );
    assert!(outcome.record.candidate.is_none());
    assert!(outcome.record.grading.is_none());
    assert!(!outcome.record.warnings.is_empty());
    assert!(outcome.record.cleanup.verified);
    assert_verifiable(&outcome.record, &outcome.record_dir);
}

#[test]
fn an_unconfirmed_second_commit_keeps_the_confirmed_history() {
    let temp = TempDir::new().unwrap();
    let mut runner = base_runner(Some(POST));
    runner
        .exec_script
        .retain(|reply| reply.contains != "rev-parse HEAD");
    // build one checkout read, commit A's two reads and commit B's pre-read
    let reads = [
        FakeExec::stdout_once("rev-parse HEAD", format!("{PRE}\n")),
        FakeExec::stdout_once("rev-parse HEAD", format!("{PRE}\n")),
        FakeExec::stdout_once("rev-parse HEAD", format!("{POST}\n")),
        FakeExec::stdout_once("rev-parse HEAD", format!("{POST}\n")),
        FakeExec::timed_out_once("rev-parse HEAD"),
    ];
    for (offset, reply) in reads.into_iter().enumerate() {
        runner.exec_script.insert(offset, reply);
    }
    let outcome = run(
        &request(
            &temp,
            CONFIG,
            "tasks/shipping-threshold/fixtures/agent-scripts/commit-twice.json",
        ),
        &runner,
    )
    .expect("an unconfirmed second commit still writes a record");
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(outcome.record.end_reason, EndReason::InternalError);
    assert_eq!(
        outcome.record.submission.absent_reason,
        Some(AbsentReason::CommitUnconfirmed)
    );
    assert_eq!(
        outcome.record.submission.commits.len(),
        1,
        "the confirmed commit must survive: {:?}",
        outcome.record.submission
    );
    assert_eq!(outcome.record.submission.commits[0].sha, POST);
    assert!(outcome.record.submission.commit.is_none());
    assert!(outcome.record.candidate.is_none());
    assert!(outcome.record.grading.is_none());
    let last = outcome.record.tools.last().expect("tools");
    assert_eq!(
        last.error_code,
        Some(rpatchtrial::run_record::ToolErrorCode::CommitUnconfirmed)
    );
    assert_eq!(
        outcome.record.error.as_ref().and_then(|error| error.code),
        Some(ErrorCode::CommitUnconfirmed)
    );
    assert_verifiable(&outcome.record, &outcome.record_dir);
}

#[test]
fn a_candidate_extraction_failure_keeps_the_confirmed_commit() {
    let temp = TempDir::new().unwrap();
    let mut runner = base_runner(Some(POST));
    runner
        .exec_script
        .retain(|reply| reply.contains != "diff --full-index");
    runner
        .exec_script
        .insert(0, FakeExec::status("diff --full-index", 128));
    let outcome = run(&request(&temp, CONFIG, FIX), &runner)
        .expect("an extraction failure still writes a record");
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(outcome.record.end_reason, EndReason::InternalError);
    assert_eq!(
        outcome
            .record
            .error
            .as_ref()
            .map(|error| (error.stage, error.code)),
        Some((Stage::Internal, Some(ErrorCode::Internal)))
    );
    assert_eq!(
        outcome.record.submission.commits.len(),
        1,
        "the confirmed commit must pair with its tool: {:?}",
        outcome.record.submission
    );
    assert_eq!(outcome.record.submission.commits[0].sha, POST);
    assert_eq!(
        outcome.record.submission.absent_reason,
        Some(AbsentReason::NoCommit)
    );
    assert!(outcome.record.candidate.is_none());
    assert!(outcome.record.grading.is_none());
    assert!(outcome
        .record
        .warnings
        .iter()
        .any(|warning| warning.contains("candidate")));
    assert_verifiable(&outcome.record, &outcome.record_dir);
}

#[test]
fn a_scripted_run_records_script_mode_before_the_task_is_read() {
    // model-tools §5: with `--model-script` the record must name the stand-in.
    // The unreadable-task record is written before the task is parsed, so the
    // switch has to happen at configuration time.
    let temp = TempDir::new().unwrap();
    let runner = FakeRunner::ready();
    let request = RunRequest {
        task_file: temp.path().join("missing-task.json"),
        config_file: path(CONFIG),
        records_dir: temp.path().join("records"),
        model_script: Some(path(FIX)),
    };
    let outcome = run(&request, &runner).expect("record");
    assert_eq!(
        outcome.record.config.model.provider, "script",
        "the record must name the scripted provider"
    );
    assert_eq!(outcome.record.config.model.base_url, "script://");

    // The same holds for the run-root lock record.
    let temp = TempDir::new().unwrap();
    fs::write(temp.path().join(".run.lock"), "pid=1\n").unwrap();
    let locked = RunRequest {
        task_file: path(TASK),
        config_file: path(CONFIG),
        records_dir: temp.path().to_path_buf(),
        model_script: Some(path(FIX)),
    };
    let outcome = run(&locked, &runner).expect("lock record");
    assert_eq!(outcome.record.config.model.provider, "script");
    assert_eq!(outcome.record.config.model.base_url, "script://");
}

#[test]
fn an_extraction_failure_after_budget_exhaustion_still_writes_a_valid_record() {
    let temp = TempDir::new().unwrap();
    let mut runner = base_runner(Some(POST));
    runner
        .exec_script
        .retain(|reply| reply.contains != "diff --full-index");
    runner
        .exec_script
        .insert(0, FakeExec::status("diff --full-index", 128));
    let outcome = run(
        &request(
            &temp,
            BUDGET3,
            "tasks/shipping-threshold/fixtures/agent-scripts/commit-twice.json",
        ),
        &runner,
    )
    .expect("an internal failure after a budget stop still writes a record");
    assert_eq!(outcome.record.end_reason, EndReason::InternalError);
    assert_eq!(
        outcome.record.usage.exhausted, None,
        "internal-error cannot carry a budget marker"
    );
    assert_eq!(
        outcome.record.submission.commits.len(),
        1,
        "the confirmed commit stays factual: {:?}",
        outcome.record.submission
    );
    assert!(outcome.record.candidate.is_none());
    assert!(outcome
        .record
        .warnings
        .iter()
        .any(|warning| warning.contains("budget")));
    assert!(outcome.record.cleanup.verified);
    assert_eq!(outcome.exit_code, 2);
    assert_verifiable(&outcome.record, &outcome.record_dir);
}

#[test]
fn a_candidate_patch_write_failure_cleans_up_and_records() {
    let temp = TempDir::new().unwrap();
    let runner = base_runner(Some(POST)).with_blocked_artifact("candidate.patch");
    let outcome = run(&request(&temp, CONFIG, FIX), &runner)
        .expect("a patch write failure still writes a record");
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(outcome.record.end_reason, EndReason::InternalError);
    assert_eq!(
        outcome.record.error.as_ref().map(|error| error.stage),
        Some(Stage::Internal)
    );
    assert!(outcome.record.candidate.is_none());
    assert!(outcome.record.grading.is_none());
    assert_eq!(
        outcome.record.submission.commits.len(),
        1,
        "the confirmed commit stays factual: {:?}",
        outcome.record.submission
    );
    assert_eq!(
        outcome.record.submission.absent_reason,
        Some(AbsentReason::NoCommit)
    );
    assert!(
        outcome.record.cleanup.attempted && outcome.record.cleanup.verified,
        "the container must still be removed and verified: {:?}",
        outcome.record.cleanup
    );
    assert!(outcome
        .record
        .warnings
        .iter()
        .any(|warning| warning.contains("candidate patch could not be written")));
    assert_verifiable(&outcome.record, &outcome.record_dir);
}

#[test]
fn an_unconfirmed_stop_after_a_commit_keeps_its_terminal_classification() {
    // The interrupted tool pins `tool-environment-failure`; a failing candidate
    // freeze must add a warning instead of rewriting the end reason, or the
    // whole record (including the confirmed commit and cleanup evidence) would
    // be rejected.
    let temp = TempDir::new().unwrap();
    let script = temp.path().join("commit-then-unconfirmed.json");
    fs::write(
        &script,
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 1,
            "steps": [
                {"respond": {"toolCalls": [{"name": "read_file", "arguments": {"path": "problem.md"}}]}},
                {"respond": {"toolCalls": [{"name": "write_file", "arguments": {"path": "shipping.py", "content": "x = 1\n"}}]}},
                {"respond": {"toolCalls": [{"name": "commit", "arguments": {"message": "m", "paths": ["shipping.py"]}}]}},
                {"respond": {"toolCalls": [{"name": "run_tests", "arguments": {}}]}},
                {"respond": {"content": "done"}}
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let mut runner = base_runner(Some(POST));
    runner
        .exec_script
        .retain(|reply| reply.contains != "stop-probe" && reply.contains != "diff --full-index");
    runner
        .exec_script
        .insert(0, FakeExec::stdout("stop-probe", "LIVE 2\n"));
    runner
        .exec_script
        .insert(0, FakeExec::status("diff --full-index", 128));
    let outcome = run(
        &RunRequest {
            task_file: path(TASK),
            config_file: path(CONFIG),
            records_dir: temp.path().to_path_buf(),
            model_script: Some(script),
        },
        &runner,
    )
    .expect("the combination still writes a record");
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(
        outcome.record.end_reason,
        EndReason::ToolEnvironmentFailure,
        "the interrupted tool must keep its end reason"
    );
    assert_eq!(
        outcome.record.error.as_ref().map(|error| error.stage),
        Some(Stage::ToolEnvironment)
    );
    assert_eq!(outcome.record.usage.exhausted, None);
    assert_eq!(
        outcome.record.submission.commits.len(),
        1,
        "the confirmed commit stays factual: {:?}",
        outcome.record.submission
    );
    assert_eq!(
        outcome.record.submission.absent_reason,
        Some(AbsentReason::NoCommit)
    );
    assert!(outcome.record.candidate.is_none());
    assert!(outcome
        .record
        .warnings
        .iter()
        .any(|warning| warning.contains("candidate patch could not be extracted")));
    assert!(outcome.record.cleanup.attempted && outcome.record.cleanup.verified);
    assert_verifiable(&outcome.record, &outcome.record_dir);
}

#[test]
fn a_readiness_failure_records_no_tool_loop_time() {
    let temp = TempDir::new().unwrap();
    let runner = FakeRunner::failing(FakeFailure::Readiness).with_image(task_image());
    let outcome = run(&request(&temp, CONFIG, FIX), &runner).expect("readiness record");
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(outcome.record.end_reason, EndReason::ToolEnvironmentFailure);
    assert!(outcome.record.requests.is_empty());
    assert!(outcome.record.tools.is_empty());
    assert_eq!(
        outcome.record.usage.wall_clock_ms, 0,
        "the tool loop never ran, so the loop wall clock must stay zero"
    );
    assert_verifiable(&outcome.record, &outcome.record_dir);
}

#[cfg(windows)]
#[test]
fn a_grading_record_write_failure_reports_no_record_and_exits_seventy() {
    let temp = TempDir::new().unwrap();
    // `create_new` over an existing directory reports ACCESS_DENIED on
    // Windows, so the grading lock cannot be taken and no grading record is
    // written; the run record still has to be complete.
    fs::create_dir_all(temp.path().join(".lock")).unwrap();
    let runner = base_runner(Some(POST));
    let outcome = run(&request(&temp, CONFIG, FIX), &runner).expect("run record is written");
    assert_eq!(outcome.exit_code, 70);
    assert!(outcome.record.candidate.is_some());
    let grading = outcome.record.grading.as_ref().expect("grading attempted");
    assert!(grading.attempted);
    assert!(grading.record_id.is_none());
    assert_eq!(
        grading.outcome,
        rpatchtrial::run_record::GradingOutcome::Error
    );
    assert!(!grading.regradable);
    assert!(outcome
        .record
        .warnings
        .iter()
        .any(|warning| warning.contains("grading record could not be written")));
    assert_verifiable(&outcome.record, &outcome.record_dir);
}

#[test]
fn the_isolation_script_proves_the_marker_is_real_and_not_in_grading_inputs() {
    let temp = TempDir::new().unwrap();
    let runner = base_runner(Some(POST));
    let outcome = run(&request(&temp, CONFIG, ISOLATION_FIRST), &runner).expect("run");
    assert_eq!(
        outcome.exit_code, 0,
        "{:?} {:?}",
        outcome.record.error, outcome.record.grading
    );
    let write = outcome
        .record
        .tools
        .iter()
        .find(|tool| tool.name == "write_file" && tool.input["path"] == "marker.tmp")
        .expect("marker write");
    assert!(write.ok);
    let read = outcome
        .record
        .tools
        .iter()
        .find(|tool| tool.name == "read_file" && tool.input["path"] == "marker.tmp")
        .expect("marker read");
    assert!(read.output.contains(SENTINEL));
    let patch = fs::read(outcome.record_dir.join("candidate.patch")).unwrap();
    assert!(!String::from_utf8_lossy(&patch).contains(SENTINEL));
    for copy in runner.copied_inputs() {
        if let Some(bytes) = copy.bytes {
            assert!(
                !String::from_utf8_lossy(&bytes).contains(SENTINEL),
                "grading input {} contains the marker",
                copy.dest
            );
        }
    }
}

#[test]
fn a_second_run_sees_a_stable_missing_code_and_exits_three() {
    let temp = TempDir::new().unwrap();
    let runner = FakeRunner::ready()
        .with_image(task_image())
        .with_exec(FakeExec::success("for c in"))
        .with_exec(FakeExec::status("marker.tmp 65537", 3))
        .with_exec(FakeExec::stdout_once("rev-parse HEAD", format!("{PRE}\n")));
    let outcome = run(&request(&temp, CONFIG, ISOLATION_SECOND), &runner).expect("run");
    assert_eq!(
        outcome.exit_code, 3,
        "{:?} {:?}",
        outcome.record.error, outcome.record.tools
    );
    assert_eq!(outcome.record.end_reason, EndReason::EndedWithoutCandidate);
    assert_eq!(
        outcome.record.tools[0].error_code,
        Some(rpatchtrial::run_record::ToolErrorCode::NotFound)
    );
    assert_eq!(
        outcome.record.environment.baseline_sha.as_deref(),
        Some(PRE)
    );
}

#[test]
fn evidence_chain_links_failure_write_retest_and_commit() {
    let temp = TempDir::new().unwrap();
    let runner = base_runner(Some(POST));
    let outcome = run(&request(&temp, CONFIG, FIX), &runner).expect("run");
    let tools = &outcome.record.tools;
    let failed = tools
        .iter()
        .find(|tool| tool.name == "run_tests" && tool.output.contains("FAILED"))
        .expect("failing test output");
    let written = tools
        .iter()
        .find(|tool| tool.name == "write_file")
        .expect("write");
    let passed = tools
        .iter()
        .rev()
        .find(|tool| tool.name == "run_tests")
        .expect("retest");
    assert!(written.seq > failed.seq);
    assert!(passed.seq > written.seq);
    let feedback = outcome
        .record
        .requests
        .iter()
        .find(|request| request.turn == failed.turn + 1)
        .expect("follow-up request");
    assert!(feedback
        .feedback
        .iter()
        .any(|item| item.tool_seq == failed.seq));
    let grading = outcome.record.grading.as_ref().unwrap();
    assert_eq!(
        grading.checks.iter().filter(|check| check.executed).count(),
        3,
        "{grading:?}"
    );
    assert!(grading
        .checks
        .iter()
        .all(|check| check.status == Some(rpatchtrial::record::CheckStatus::Pass)));
    assert_eq!(
        outcome.record.candidate.as_ref().unwrap().bytes,
        patch().len() as u64
    );
}

#[test]
fn run_record_is_written_even_when_grading_is_not_regradable() {
    let temp = TempDir::new().unwrap();
    let runner = base_runner(Some(POST));
    let outcome = run(&request(&temp, CONFIG, FIX), &runner).expect("run");
    let grading = outcome.record.grading.as_ref().unwrap();
    if !grading.regradable {
        assert!(matches!(
            grading.regradable_reason,
            Some(RegradableReason::RecordLockConflict)
                | Some(RegradableReason::CandidateMissing)
                | Some(RegradableReason::SnapshotMissing)
        ));
    }
}

#[test]
fn empty_diff_is_ended_without_a_candidate() {
    let temp = TempDir::new().unwrap();
    let runner = base_runner_custom(Some(POST), Some(b""), 0);
    let outcome = run(&request(&temp, CONFIG, FIX), &runner).expect("run");
    assert_eq!(outcome.exit_code, 3);
    assert_eq!(outcome.record.end_reason, EndReason::EndedWithoutCandidate);
    assert_eq!(
        outcome.record.submission.absent_reason,
        Some(AbsentReason::EmptyDiff)
    );
    assert!(outcome.record.candidate.is_none());
    assert!(outcome.record.grading.is_none());
}

#[test]
fn a_model_service_failure_records_its_stage_and_still_cleans_up() {
    let temp = TempDir::new().unwrap();
    let script = temp.path().join("unauthorized.json");
    fs::write(
        &script,
        b"{\"schemaVersion\":1,\"steps\":[{\"respond\":{\"error\":{\"kind\":\"http\",\"status\":401,\"message\":\"denied\"}}}]}",
    )
    .unwrap();
    let runner = FakeRunner::ready()
        .with_image(task_image())
        .with_exec(FakeExec::success("for c in"))
        .with_exec(FakeExec::stdout_once("rev-parse HEAD", format!("{PRE}\n")));
    let mut request = request(&temp, CONFIG, FIX);
    request.model_script = Some(script);
    let outcome = run(&request, &runner).expect("run");
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(outcome.record.end_reason, EndReason::ModelServiceError);
    assert_eq!(
        outcome.record.error.as_ref().map(|error| error.stage),
        Some(Stage::ModelService)
    );
    assert_eq!(outcome.record.requests.len(), 1);
    assert!(outcome.record.cleanup.verified);
}

#[test]
fn a_patch_apply_failure_keeps_the_candidate_and_exits_one() {
    let temp = TempDir::new().unwrap();
    let runner = base_runner_custom(Some(POST), Some(&patch()), 1);
    let outcome = run(&request(&temp, CONFIG, FIX), &runner).expect("run");
    assert_eq!(outcome.exit_code, 1);
    assert!(outcome.record.candidate.is_some());
    let grading = outcome.record.grading.as_ref().expect("grading");
    assert_eq!(
        grading.outcome,
        rpatchtrial::run_record::GradingOutcome::Failed
    );
    assert_eq!(grading.stage, Some(Stage::PatchApply));
    assert!(grading.checks.iter().all(|check| !check.executed));
}

#[test]
fn cleanup_failure_is_a_warning_not_a_verdict_change() {
    let temp = TempDir::new().unwrap();
    let mut runner = base_runner(Some(POST));
    runner.failure = Some(FakeFailure::Cleanup);
    let outcome = run(&request(&temp, CONFIG, FIX), &runner).expect("run");
    assert_eq!(outcome.exit_code, 0);
    assert!(outcome.record.cleanup.attempted);
    assert_eq!(outcome.record.cleanup.container_removed, Some(false));
    assert!(!outcome.record.cleanup.verified);
    assert!(!outcome.record.warnings.is_empty());
}

#[test]
fn a_readiness_failure_keeps_the_container_and_records_cleanup() {
    let temp = TempDir::new().unwrap();
    let runner = FakeRunner::failing(FakeFailure::Readiness).with_image(task_image());
    let outcome = run(&request(&temp, CONFIG, FIX), &runner).expect("run");
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(outcome.record.end_reason, EndReason::ToolEnvironmentFailure);
    assert_eq!(
        outcome.record.error.as_ref().map(|error| error.stage),
        Some(Stage::Environment)
    );
    assert!(outcome.record.environment.container_id.is_some());
    assert!(outcome.record.cleanup.attempted);
    assert!(outcome.record.cleanup.verified);
    assert!(outcome.record.requests.is_empty());
}

#[test]
fn a_grading_error_keeps_the_candidate_and_exits_two() {
    let temp = TempDir::new().unwrap();
    let runner = base_runner(Some(POST)).with_result_bytes(
        b"{\"id\":\"goal-5000\",\"status\":\"pass\",\"detail\":null}\n".to_vec(),
    );
    let outcome = run(&request(&temp, CONFIG, FIX), &runner).expect("run");
    assert_eq!(outcome.exit_code, 2);
    assert!(outcome.record.candidate.is_some());
    let grading = outcome.record.grading.as_ref().expect("grading");
    assert_eq!(
        grading.outcome,
        rpatchtrial::run_record::GradingOutcome::Error
    );
    assert_eq!(grading.stage, Some(Stage::GradingIncomplete));
    assert!(grading.regradable);
}
