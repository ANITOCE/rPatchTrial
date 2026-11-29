use std::time::{Duration, Instant};

use rpatchtrial::agent_tools::{
    classify_wrapper, container_path, resolve_wrapper, truncate_output, validate_path,
    ContainerToolExecutor, Interrupted, MarkerState, ToolError, ToolExecutor, WrapperDecision,
    WrapperVerdict,
};
use rpatchtrial::docker::{FakeExec, FakeFailure, FakeRunner, WriteFileFailure};
use rpatchtrial::error::{ErrorCode, Stage};
use rpatchtrial::model::{ToolCall, ToolObservation};
use rpatchtrial::run_config::parse_config;
use rpatchtrial::task::Budgets;
use serde_json::{json, Value};

const PRE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const POST: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn config(
    read_limit: u64,
    output_limit: u64,
    tool_timeout: u64,
) -> rpatchtrial::run_config::ResolvedConfig {
    let value = json!({
        "schemaVersion": 1,
        "model": {"provider": "deepseek", "id": "deepseek-flash", "baseUrl": "https://api.deepseek.com"},
        "limits": {
            "maxFileReadBytes": read_limit,
            "maxToolOutputBytes": output_limit,
            "toolTimeoutSeconds": tool_timeout,
            "wallClockSeconds": 60
        },
        "developmentTests": {"command": ["python3", "-m", "pytest", "-q"], "timeoutSeconds": tool_timeout}
    });
    parse_config(
        value.to_string().as_bytes(),
        &Budgets {
            agent_wall_clock_seconds: 60,
            max_model_requests: 10,
        },
    )
    .expect("config parses")
}

fn call(name: &str, arguments: Value) -> ToolCall {
    ToolCall {
        id: "call-1".to_string(),
        name: name.to_string(),
        arguments: arguments.to_string(),
    }
}

fn executor<'a>(
    runner: &'a FakeRunner,
    config: rpatchtrial::run_config::ResolvedConfig,
) -> ContainerToolExecutor<'a> {
    ContainerToolExecutor::new(
        runner,
        rpatchtrial::docker::ContainerId("fake-container".into()),
        config,
    )
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(30)
}

#[test]
fn paths_must_stay_relative_and_out_of_git() {
    for valid in ["shipping.py", "src/a/b.py", "a-b_c.txt", "*.py"] {
        validate_path(valid).expect(valid);
    }
    for invalid in [
        "",
        "/etc/passwd",
        "../secret",
        "a/../../b",
        "a//b",
        ".git/config",
        ".git",
        "a\\b",
        "./a",
    ] {
        assert_eq!(
            validate_path(invalid),
            Err(ToolError::PathOutsideWorkspace),
            "{invalid:?}"
        );
    }
    assert_eq!(container_path("a/b.py"), "/workspace/repo/a/b.py");
}

#[test]
fn truncation_respects_utf8_boundaries_and_marks_the_output() {
    assert_eq!(truncate_output("abc", 3), ("abc".to_string(), false));
    assert_eq!(
        truncate_output("abcd", 3),
        ("abc\n[truncated]".to_string(), true)
    );
    let (text, truncated) = truncate_output("ééé", 3);
    assert!(truncated);
    assert!(text.starts_with("é\n[truncated]"), "{text:?}");
    assert!(text.is_char_boundary(0));
}

#[test]
fn read_file_truncates_at_the_model_visible_limit() {
    let runner = FakeRunner::ready()
        .with_exec(FakeExec::stdout("realpath", "/workspace/repo/a.txt\n"))
        .with_exec(FakeExec::stdout("head -c", "0123456789"));
    let mut tools = executor(&runner, config(5, 16384, 30));
    let outcome = tools.execute(&call("read_file", json!({"path": "a.txt"})), deadline());
    assert!(outcome.ok, "{outcome:?}");
    assert_eq!(outcome.output, "01234");
    assert!(outcome.truncated);
}

#[test]
fn read_file_maps_missing_and_directory_targets() {
    let missing = FakeRunner::ready()
        .with_exec(FakeExec::stdout("realpath", "/workspace/repo/a.txt\n"))
        .with_exec(FakeExec::status("head -c", 3));
    let mut tools = executor(&missing, config(100, 1000, 30));
    let outcome = tools.execute(&call("read_file", json!({"path": "a.txt"})), deadline());
    assert_eq!(outcome.error_code, Some(ToolError::NotFound));
    assert!(!outcome.ok);

    let directory = FakeRunner::ready()
        .with_exec(FakeExec::stdout("realpath", "/workspace/repo/a.txt\n"))
        .with_exec(FakeExec::status("head -c", 4));
    let mut tools = executor(&directory, config(100, 1000, 30));
    let outcome = tools.execute(&call("read_file", json!({"path": "a.txt"})), deadline());
    assert_eq!(outcome.error_code, Some(ToolError::NotAFile));
}

#[test]
fn read_file_rejects_symlink_escapes() {
    let runner = FakeRunner::ready().with_exec(FakeExec::stdout("realpath", "/etc/passwd\n"));
    let mut tools = executor(&runner, config(100, 1000, 30));
    let outcome = tools.execute(&call("read_file", json!({"path": "escape"})), deadline());
    assert_eq!(outcome.error_code, Some(ToolError::PathOutsideWorkspace));
    assert_eq!(outcome.fatal, None);
}

#[test]
fn write_file_is_verified_without_the_read_limit() {
    let runner =
        FakeRunner::ready().with_exec(FakeExec::stdout("realpath", "/workspace/repo/a.txt\n"));
    let mut tools = executor(&runner, config(1, 16384, 30));
    let outcome = tools.execute(
        &call("write_file", json!({"path": "a.txt", "content": "ab"})),
        deadline(),
    );
    assert!(outcome.ok, "{outcome:?}");
    assert!(!outcome.output.is_empty() || outcome.ok);
    let writes = runner.written_files();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].contents, b"ab");
}

#[test]
fn write_verification_failure_is_a_tool_failure_with_a_warning() {
    let runner = FakeRunner::ready()
        .with_exec(FakeExec::stdout("realpath", "/workspace/repo/a.txt\n"))
        .with_write_failure(WriteFileFailure::VerifyFailed {
            expected: "sha256:aa".to_string(),
            actual: "sha256:bb".to_string(),
        });
    let mut tools = executor(&runner, config(100, 1000, 30));
    let outcome = tools.execute(
        &call("write_file", json!({"path": "a.txt", "content": "ab"})),
        deadline(),
    );
    assert_eq!(outcome.error_code, Some(ToolError::WriteVerifyFailed));
    assert!(!outcome.warnings.is_empty());
}

#[test]
fn delete_file_reports_missing_targets() {
    let runner = FakeRunner::ready()
        .with_exec(FakeExec::stdout("realpath", "/workspace/repo/a.txt\n"))
        .with_exec(FakeExec::status("rm -f", 3));
    let mut tools = executor(&runner, config(100, 1000, 30));
    let outcome = tools.execute(&call("delete_file", json!({"path": "a.txt"})), deadline());
    assert_eq!(outcome.error_code, Some(ToolError::NotFound));
}

fn normal_wrapper_replies() -> FakeRunner {
    FakeRunner::ready()
        .with_exec(FakeExec::status("runcmd", 0))
        .with_exec(FakeExec::stdout(
            "rc:",
            "rc:1:0\ndone:1:0\ntimeout:0\npgid:1:123\n",
        ))
        .with_exec(FakeExec::stdout("stop-probe", "LIVE 0\n"))
}

#[test]
fn run_tests_normal_return_is_fed_back_as_a_normal_exit() {
    let runner = normal_wrapper_replies();
    let mut tools = executor(&runner, config(100, 1000, 30));
    let outcome = tools.execute(&call("run_tests", json!({})), deadline());
    assert!(outcome.ok, "{outcome:?}");
    assert_eq!(outcome.exit_code, Some(0));
    assert_eq!(outcome.interrupted, None);
}

#[test]
fn run_tests_reports_a_confirmed_tool_timeout() {
    let runner = FakeRunner::ready()
        .with_exec(FakeExec::status("runcmd", 0))
        .with_exec(FakeExec::stdout(
            "rc:",
            "rc:1:137\ndone:0:\ntimeout:1\npgid:1:123\n",
        ))
        .with_exec(FakeExec::stdout("stop-probe", "LIVE 0\n"));
    let mut tools = executor(&runner, config(100, 1000, 1));
    let outcome = tools.execute(&call("run_tests", json!({})), deadline());
    assert_eq!(outcome.interrupted, Some(Interrupted::ToolTimeout));
    assert_eq!(outcome.exit_code, Some(137));
    assert!(outcome.ok);
}

#[test]
fn missing_done_without_a_timer_is_stop_unconfirmed() {
    let runner = FakeRunner::ready()
        .with_exec(FakeExec::status("runcmd", 0))
        .with_exec(FakeExec::stdout(
            "rc:",
            "rc:1:0\ndone:0:\ntimeout:0\npgid:1:123\n",
        ));
    let mut tools = executor(&runner, config(100, 1000, 30));
    let outcome = tools.execute(&call("run_tests", json!({})), deadline());
    assert_eq!(outcome.interrupted, Some(Interrupted::StopUnconfirmed));
    assert_eq!(
        outcome.fatal.as_ref().map(|error| error.stage),
        Some(Stage::ToolEnvironment)
    );
}

#[test]
fn natural_ninety_is_a_normal_exit_code() {
    let runner = FakeRunner::ready()
        .with_exec(FakeExec::status("runcmd", 0))
        .with_exec(FakeExec::stdout(
            "rc:",
            "rc:1:90\ndone:1:90\ntimeout:0\npgid:1:123\n",
        ))
        .with_exec(FakeExec::stdout("stop-probe", "LIVE 0\n"));
    let mut tools = executor(&runner, config(100, 1000, 30));
    let outcome = tools.execute(&call("run_tests", json!({})), deadline());
    assert_eq!(outcome.exit_code, Some(90));
    assert_eq!(outcome.interrupted, None);
    assert!(outcome.ok);
    assert_eq!(outcome.fatal, None);
}

#[test]
fn inner_self_check_failure_is_a_tool_environment_error() {
    let runner = FakeRunner::ready()
        .with_exec(FakeExec::status("runcmd", 0))
        .with_exec(FakeExec::stdout(
            "rc:",
            "rc:1:90\ndone:0:\ntimeout:0\npgid:0:\n",
        ));
    let mut tools = executor(&runner, config(100, 1000, 30));
    let outcome = tools.execute(&call("run_tests", json!({})), deadline());
    assert_eq!(
        outcome.fatal.as_ref().map(|error| error.stage),
        Some(Stage::ToolEnvironment)
    );
    assert_eq!(outcome.interrupted, None);
}

#[test]
fn outer_wrapper_failure_is_a_tool_environment_error() {
    let runner = FakeRunner::ready().with_exec(FakeExec::status("runcmd", 91));
    let mut tools = executor(&runner, config(100, 1000, 30));
    let outcome = tools.execute(&call("run_tests", json!({})), deadline());
    assert_eq!(
        outcome.fatal.as_ref().map(|error| error.stage),
        Some(Stage::ToolEnvironment)
    );
}

#[test]
fn command_that_cannot_start_is_a_tool_environment_error() {
    let runner = FakeRunner::ready()
        .with_exec(FakeExec::status("runcmd", 0))
        .with_exec(FakeExec::stdout(
            "rc:",
            "rc:1:127\ndone:1:127\ntimeout:0\npgid:1:123\n",
        ));
    let mut tools = executor(&runner, config(100, 1000, 30));
    let outcome = tools.execute(&call("run_tests", json!({})), deadline());
    assert_eq!(
        outcome.fatal.as_ref().map(|error| error.stage),
        Some(Stage::ToolEnvironment)
    );
}

#[test]
fn live_processes_after_a_normal_return_are_stop_unconfirmed() {
    let runner = FakeRunner::ready()
        .with_exec(FakeExec::status("runcmd", 0))
        .with_exec(FakeExec::stdout(
            "rc:",
            "rc:1:0\ndone:1:0\ntimeout:0\npgid:1:123\n",
        ))
        .with_exec(FakeExec::stdout("stop-probe", "LIVE 2\n"));
    let mut tools = executor(&runner, config(100, 1000, 30));
    let outcome = tools.execute(&call("run_tests", json!({})), deadline());
    assert_eq!(outcome.interrupted, Some(Interrupted::StopUnconfirmed));
}

fn commit_runner() -> FakeRunner {
    FakeRunner::ready()
        .with_exec(FakeExec::stdout(
            "realpath",
            "/workspace/repo/shipping.py\n",
        ))
        .with_exec(FakeExec::status("if [ -d", 0))
        .with_exec(FakeExec::stdout_once("rev-parse HEAD", format!("{PRE}\n")))
        .with_exec(FakeExec::status("read-tree HEAD", 0))
        .with_exec(FakeExec::status("add -A", 0))
        .with_exec(FakeExec::status("diff --cached --quiet", 1))
        .with_exec(FakeExec::status("commit --no-verify", 0))
        .with_exec(FakeExec::stdout_once("rev-parse HEAD", format!("{POST}\n")))
}

#[test]
fn commit_freezes_one_literal_file_and_returns_a_structured_sha() {
    let runner = commit_runner();
    let mut tools = executor(&runner, config(100, 1, 30));
    let outcome = tools.execute(
        &call(
            "commit",
            json!({"message": "fix", "paths": ["shipping.py"]}),
        ),
        deadline(),
    );
    assert!(outcome.ok, "{outcome:?}");
    assert_eq!(outcome.commit_sha.as_deref(), Some(POST));
    let log = runner.exec_commands().join("\n");
    assert!(log.contains("--literal-pathspecs"), "{log}");
    assert!(log.contains("read-tree HEAD"), "{log}");
    assert!(log.contains("commit --no-verify"), "{log}");
}

#[test]
fn commit_rejects_multiple_paths_and_directories() {
    let multiple = FakeRunner::ready();
    let mut tools = executor(&multiple, config(100, 1000, 30));
    let outcome = tools.execute(
        &call(
            "commit",
            json!({"message": "fix", "paths": ["a.py", "b.py"]}),
        ),
        deadline(),
    );
    assert_eq!(outcome.error_code, Some(ToolError::PathNotAllowed));

    let directory = FakeRunner::ready()
        .with_exec(FakeExec::stdout("realpath", "/workspace/repo/src\n"))
        .with_exec(FakeExec::status("if [ -d", 4));
    let mut tools = executor(&directory, config(100, 1000, 30));
    let outcome = tools.execute(
        &call("commit", json!({"message": "fix", "paths": ["src"]})),
        deadline(),
    );
    assert_eq!(outcome.error_code, Some(ToolError::PathNotAllowed));
}

#[test]
fn commit_uses_the_three_state_diff_probe_and_rolls_back() {
    let nothing = FakeRunner::ready()
        .with_exec(FakeExec::stdout(
            "realpath",
            "/workspace/repo/shipping.py\n",
        ))
        .with_exec(FakeExec::status("if [ -d", 0))
        .with_exec(FakeExec::stdout_once("rev-parse HEAD", format!("{PRE}\n")))
        .with_exec(FakeExec::status("read-tree HEAD", 0))
        .with_exec(FakeExec::status("add -A", 0))
        .with_exec(FakeExec::status("diff --cached --quiet", 0))
        .with_exec(FakeExec::status("read-tree HEAD", 0));
    let mut tools = executor(&nothing, config(100, 1000, 30));
    let outcome = tools.execute(
        &call(
            "commit",
            json!({"message": "fix", "paths": ["shipping.py"]}),
        ),
        deadline(),
    );
    assert_eq!(outcome.error_code, Some(ToolError::NothingToCommit));
    let log = nothing.exec_commands().join("\n");
    let rollbacks = log.matches("read-tree HEAD").count();
    assert!(rollbacks >= 2, "expected a rollback, log: {log}");

    let failure = FakeRunner::ready()
        .with_exec(FakeExec::stdout(
            "realpath",
            "/workspace/repo/shipping.py\n",
        ))
        .with_exec(FakeExec::status("if [ -d", 0))
        .with_exec(FakeExec::stdout_once("rev-parse HEAD", format!("{PRE}\n")))
        .with_exec(FakeExec::status_once("read-tree HEAD", 0))
        .with_exec(FakeExec::status("add -A", 0))
        .with_exec(FakeExec::status("diff --cached --quiet", 2))
        .with_exec(FakeExec::status("read-tree HEAD", 0));
    let mut tools = executor(&failure, config(100, 1000, 30));
    let outcome = tools.execute(
        &call(
            "commit",
            json!({"message": "fix", "paths": ["shipping.py"]}),
        ),
        deadline(),
    );
    assert!(!outcome.ok);
    assert!(
        failure
            .exec_commands()
            .join("\n")
            .matches("read-tree HEAD")
            .count()
            >= 2
    );
}

#[test]
fn commit_reads_post_head_even_when_the_commit_command_fails() {
    let runner = FakeRunner::ready()
        .with_exec(FakeExec::stdout(
            "realpath",
            "/workspace/repo/shipping.py\n",
        ))
        .with_exec(FakeExec::status("if [ -d", 0))
        .with_exec(FakeExec::stdout_once("rev-parse HEAD", format!("{PRE}\n")))
        .with_exec(FakeExec::status("read-tree HEAD", 0))
        .with_exec(FakeExec::status("add -A", 0))
        .with_exec(FakeExec::status("diff --cached --quiet", 1))
        .with_exec(FakeExec::status("commit --no-verify", 1))
        .with_exec(FakeExec::stdout_once("rev-parse HEAD", format!("{POST}\n")));
    let mut tools = executor(&runner, config(100, 1000, 30));
    let outcome = tools.execute(
        &call(
            "commit",
            json!({"message": "fix", "paths": ["shipping.py"]}),
        ),
        deadline(),
    );
    assert!(outcome.ok, "{outcome:?}");
    assert_eq!(outcome.commit_sha.as_deref(), Some(POST));
}

#[test]
fn unchanged_head_is_not_a_new_commit() {
    let runner = FakeRunner::ready()
        .with_exec(FakeExec::stdout(
            "realpath",
            "/workspace/repo/shipping.py\n",
        ))
        .with_exec(FakeExec::status("if [ -d", 0))
        .with_exec(FakeExec::stdout_once("rev-parse HEAD", format!("{PRE}\n")))
        .with_exec(FakeExec::status("read-tree HEAD", 0))
        .with_exec(FakeExec::status("add -A", 0))
        .with_exec(FakeExec::status("diff --cached --quiet", 1))
        .with_exec(FakeExec::status("commit --no-verify", 0))
        .with_exec(FakeExec::stdout_once("rev-parse HEAD", format!("{PRE}\n")))
        .with_exec(FakeExec::status("read-tree HEAD", 0));
    let mut tools = executor(&runner, config(100, 1000, 30));
    let outcome = tools.execute(
        &call(
            "commit",
            json!({"message": "fix", "paths": ["shipping.py"]}),
        ),
        deadline(),
    );
    assert_eq!(outcome.error_code, Some(ToolError::NothingToCommit));
    assert_eq!(outcome.commit_sha, None);
}

#[test]
fn unreadable_post_head_is_commit_unconfirmed() {
    let runner = FakeRunner::ready()
        .with_exec(FakeExec::stdout(
            "realpath",
            "/workspace/repo/shipping.py\n",
        ))
        .with_exec(FakeExec::status("if [ -d", 0))
        .with_exec(FakeExec::stdout_once("rev-parse HEAD", format!("{PRE}\n")))
        .with_exec(FakeExec::status("read-tree HEAD", 0))
        .with_exec(FakeExec::status("add -A", 0))
        .with_exec(FakeExec::status("diff --cached --quiet", 1))
        .with_exec(FakeExec::status("commit --no-verify", 0))
        .with_exec(FakeExec::timed_out("rev-parse HEAD"))
        .with_exec(FakeExec::status("read-tree HEAD", 0));
    let mut tools = executor(&runner, config(100, 1000, 30));
    let outcome = tools.execute(
        &call(
            "commit",
            json!({"message": "fix", "paths": ["shipping.py"]}),
        ),
        deadline(),
    );
    assert_eq!(outcome.error_code, Some(ToolError::CommitUnconfirmed));
    assert_eq!(outcome.interrupted, None);
    assert_eq!(
        outcome.fatal.as_ref().map(|error| error.code),
        Some(Some(ErrorCode::Internal))
    );
    assert!(!outcome.warnings.is_empty());
}

#[test]
fn unknown_tools_and_bad_arguments_are_stable_feedback() {
    let runner = FakeRunner::ready();
    let mut tools = executor(&runner, config(100, 1000, 30));
    let unknown = tools.execute(&call("shell", json!({"cmd": "rm -rf /"})), deadline());
    assert_eq!(unknown.error_code, Some(ToolError::UnknownTool));

    let mut bad = call("read_file", json!({}));
    bad.arguments = "not json".to_string();
    let invalid = tools.execute(&bad, deadline());
    assert_eq!(invalid.error_code, Some(ToolError::InvalidArguments));
}

#[test]
fn a_recorded_tool_input_is_always_a_json_object() {
    // `contracts/run-record.schema.json` types `tools[].input` as an object, so
    // arguments the model sent as an array must be wrapped before they are
    // recorded.
    let runner = FakeRunner::ready();
    let mut tools = executor(&runner, config(100, 1000, 30));
    let mut array = call("shell", json!([1, 2]));
    array.arguments = "[1, 2]".to_string();
    let outcome = tools.execute(&array, deadline());
    assert_eq!(outcome.error_code, Some(ToolError::UnknownTool));
    assert!(
        outcome.input.is_object(),
        "recorded input must stay an object: {:?}",
        outcome.input
    );
    assert_eq!(outcome.input["raw"], "[1, 2]");
}

#[test]
fn observations_feed_scripted_matches() {
    let runner = FakeRunner::ready()
        .with_exec(FakeExec::stdout("realpath", "/workspace/repo/a.txt\n"))
        .with_exec(FakeExec::status("head -c", 3));
    let mut tools = executor(&runner, config(100, 1000, 30));
    tools.execute(&call("read_file", json!({"path": "a.txt"})), deadline());
    let observation = tools.last_observation().expect("observation");
    assert_eq!(
        observation,
        ToolObservation {
            ok: false,
            error_code: Some("not-found".to_string()),
            exit_code: None,
            output: observation.output.clone(),
        }
    );
}

fn markers(rc: Option<&str>, done: Option<&str>, timeout: bool, pgid: Option<&str>) -> MarkerState {
    MarkerState {
        rc: rc.map(str::to_string),
        done: done.map(str::to_string),
        timeout,
        pgid: pgid.map(str::to_string),
    }
}

type JudgementCase = (
    &'static str,
    i32,
    Option<MarkerState>,
    Option<bool>,
    WrapperVerdict,
);

/// T033: the eleven rows of `contracts/model-tools.md` §3.5, first match wins.
#[test]
fn the_wrapper_judgement_table_matches_the_contract() {
    let cases: Vec<JudgementCase> = vec![
        (
            "row 1 outer marker failure",
            90,
            Some(markers(Some("0"), Some("0"), false, Some("11"))),
            None,
            WrapperVerdict::Environment("the wrapper could not establish its markers"),
        ),
        (
            "row 1 outer rc failure",
            91,
            None,
            None,
            WrapperVerdict::Environment("the wrapper could not establish its markers"),
        ),
        (
            "row 2 host deadline",
            -1,
            None,
            None,
            WrapperVerdict::StopUnconfirmed {
                contradiction: false,
            },
        ),
        (
            "row 3 wrapper never finished",
            0,
            Some(markers(None, None, false, None)),
            None,
            WrapperVerdict::StopUnconfirmed {
                contradiction: false,
            },
        ),
        (
            "row 3 markers unreadable",
            0,
            None,
            None,
            WrapperVerdict::StopUnconfirmed {
                contradiction: false,
            },
        ),
        (
            "row 4 inner self check 90",
            0,
            Some(markers(Some("90"), None, false, None)),
            None,
            WrapperVerdict::Environment("the inner wrapper failed its own checks"),
        ),
        (
            "row 4 inner self check 91",
            0,
            Some(markers(Some("91"), None, false, Some("12"))),
            None,
            WrapperVerdict::Environment("the inner wrapper failed its own checks"),
        ),
        (
            "row 5 command missing 127",
            0,
            Some(markers(Some("0"), Some("127"), false, Some("13"))),
            None,
            WrapperVerdict::Environment("the development-test command could not start"),
        ),
        (
            "row 5 command missing 126",
            0,
            Some(markers(Some("0"), Some("126"), false, Some("13"))),
            None,
            WrapperVerdict::Environment("the development-test command could not start"),
        ),
        (
            "row 6 natural return with live zero",
            0,
            Some(markers(Some("0"), Some("1"), false, Some("14"))),
            Some(true),
            WrapperVerdict::Returned { exit_code: 1 },
        ),
        (
            "row 6 natural 90 is an ordinary exit code",
            0,
            Some(markers(Some("0"), Some("90"), false, Some("14"))),
            Some(true),
            WrapperVerdict::Returned { exit_code: 90 },
        ),
        (
            "row 6 natural 137 is an ordinary exit code",
            0,
            Some(markers(Some("0"), Some("137"), false, Some("14"))),
            Some(true),
            WrapperVerdict::Returned { exit_code: 137 },
        ),
        (
            "row 7 returned but group still alive",
            0,
            Some(markers(Some("0"), Some("0"), false, Some("14"))),
            Some(false),
            WrapperVerdict::StopUnconfirmed {
                contradiction: false,
            },
        ),
        (
            "row 7 returned but probe unknown",
            0,
            Some(markers(Some("0"), Some("0"), false, Some("14"))),
            None,
            WrapperVerdict::StopUnconfirmed {
                contradiction: false,
            },
        ),
        (
            "row 8 timer fired and group stopped",
            0,
            Some(markers(Some("137"), None, true, Some("15"))),
            Some(true),
            WrapperVerdict::TimedOut,
        ),
        (
            "row 9 timer fired but group alive",
            0,
            Some(markers(Some("137"), None, true, Some("15"))),
            Some(false),
            WrapperVerdict::StopUnconfirmed {
                contradiction: false,
            },
        ),
        (
            "row 9 timer fired without 137",
            0,
            Some(markers(Some("0"), None, true, Some("15"))),
            Some(true),
            WrapperVerdict::StopUnconfirmed {
                contradiction: false,
            },
        ),
        (
            "row 9 timer fired without a valid group",
            0,
            Some(markers(Some("137"), None, true, Some("0"))),
            Some(true),
            WrapperVerdict::StopUnconfirmed {
                contradiction: false,
            },
        ),
        (
            "row 9 timer fired without any group",
            0,
            Some(markers(Some("137"), None, true, None)),
            Some(true),
            WrapperVerdict::StopUnconfirmed {
                contradiction: false,
            },
        ),
        (
            "row 10 external stop",
            0,
            Some(markers(Some("0"), None, false, Some("16"))),
            None,
            WrapperVerdict::StopUnconfirmed {
                contradiction: false,
            },
        ),
        (
            "row 11 broken arbitration",
            0,
            Some(markers(Some("137"), Some("0"), true, Some("17"))),
            Some(true),
            WrapperVerdict::StopUnconfirmed {
                contradiction: true,
            },
        ),
    ];
    for (name, status, state, stopped, expected) in cases {
        let decision = classify_wrapper(status, state.as_ref());
        let verdict = resolve_wrapper(&decision, stopped);
        assert_eq!(verdict, expected, "{name}");
    }
}

#[test]
fn a_timed_out_run_that_could_not_be_confirmed_never_reports_a_normal_exit() {
    let decision = classify_wrapper(0, Some(&markers(Some("137"), None, true, None)));
    assert_eq!(decision, WrapperDecision::Timed { confirmable: false });
    assert_eq!(
        resolve_wrapper(&decision, Some(true)),
        WrapperVerdict::StopUnconfirmed {
            contradiction: false
        }
    );
}

#[test]
fn an_undeclared_argument_is_rejected_before_dispatch() {
    let runner = FakeRunner::ready();
    let mut tools = executor(&runner, config(1000, 1000, 30));
    for (name, arguments) in [
        ("run_tests", json!({"timeoutSeconds": 5})),
        ("read_file", json!({"path": "a.txt", "offset": 2})),
        (
            "write_file",
            json!({"path": "a.txt", "content": "x", "mode": "append"}),
        ),
        ("delete_file", json!({"path": "a.txt", "recursive": true})),
        (
            "commit",
            json!({"message": "m", "paths": ["a.txt"], "amend": true}),
        ),
    ] {
        let outcome = tools.execute(&call(name, arguments), deadline());
        assert!(!outcome.ok, "{name} accepted an undeclared key");
        assert_eq!(
            outcome.error_code,
            Some(ToolError::InvalidArguments),
            "{name}"
        );
    }
    assert!(
        runner.exec_commands().is_empty(),
        "a malformed call must not reach the container: {:?}",
        runner.exec_commands()
    );
}

#[test]
fn a_docker_exec_failure_is_stop_unconfirmed_not_an_environment_error() {
    // model-tools §3.5 row 2: a failing `docker exec` leaves the process group
    // unknown, so the run must stop as `stop-unconfirmed`.
    let runner = FakeRunner::failing(FakeFailure::Exec);
    let mut tools = executor(&runner, config(1000, 1000, 30));
    let outcome = tools.execute(&call("run_tests", json!({})), deadline());
    assert_eq!(outcome.interrupted, Some(Interrupted::StopUnconfirmed));
    assert!(!outcome.ok);
    let fatal = outcome.fatal.expect("fatal");
    assert_eq!(fatal.stage, Stage::ToolEnvironment);
    assert_eq!(fatal.code, Some(ErrorCode::ToolEnvironment));
}

/// Drives the real entry point with scripted markers and a scripted probe.
fn run_tests_with(markers: &str, probe: &str) -> rpatchtrial::agent_tools::ToolOutcome {
    run_tests_with_probe(markers, FakeExec::stdout("stop-probe", probe))
}

fn run_tests_with_probe(markers: &str, probe: FakeExec) -> rpatchtrial::agent_tools::ToolOutcome {
    run_tests_with_markers(FakeExec::stdout_once("rc:", markers), probe)
}

fn run_tests_with_markers(
    markers: FakeExec,
    probe: FakeExec,
) -> rpatchtrial::agent_tools::ToolOutcome {
    let runner = FakeRunner::ready()
        .with_exec(FakeExec::success("for c in"))
        .with_exec(FakeExec::stdout("runcmd", ""))
        .with_exec(markers)
        .with_exec(probe);
    let mut tools = executor(&runner, config(1000, 1000, 30));
    tools.execute(&call("run_tests", json!({})), deadline())
}

#[test]
fn a_failed_or_unusable_marker_collection_is_stop_unconfirmed() {
    // The collection command itself must succeed, and `.rc` must be numeric:
    // otherwise no row of the arbitration can be trusted, even when the probe
    // confirms the group is gone.
    let complete = "rc:1:0\ndone:1:0\ntimeout:0\npgid:1:42\n";
    let failed_reader = run_tests_with_markers(
        FakeExec::failing_stdout_once("rc:", complete, 1),
        FakeExec::stdout("stop-probe", "LIVE 0\n"),
    );
    assert_eq!(
        failed_reader.interrupted,
        Some(Interrupted::StopUnconfirmed),
        "a collection command that reports failure must not be trusted: {failed_reader:?}"
    );
    assert!(!failed_reader.ok);
    for markers in [
        "rc:1:abc\ndone:1:0\ntimeout:0\npgid:1:42\n",
        "rc:1:9x\ndone:1:0\ntimeout:0\npgid:1:42\n",
    ] {
        let outcome = run_tests_with(markers, "LIVE 0\n");
        assert_eq!(
            outcome.interrupted,
            Some(Interrupted::StopUnconfirmed),
            "a non-numeric .rc must not complete the run: {outcome:?}"
        );
        assert!(!outcome.ok);
    }
    let clean = run_tests_with(complete, "LIVE 0\n");
    assert!(clean.ok, "{clean:?}");
}

#[test]
fn only_an_exact_probe_line_confirms_that_the_group_stopped() {
    // The probe contract is "stdout is exactly `LIVE 0` (a trailing newline is
    // allowed)"; decorated or unreadable results mean the group is unknown.
    let clean = run_tests_with("rc:1:0\ndone:1:0\ntimeout:0\npgid:1:42\n", "LIVE 0\n");
    assert!(
        clean.ok,
        "the exact probe line confirms the stop: {clean:?}"
    );
    assert_eq!(clean.interrupted, None);
    let bare = run_tests_with("rc:1:0\ndone:1:0\ntimeout:0\npgid:1:42\n", "LIVE 0");
    assert!(
        bare.ok,
        "a missing trailing newline is still exact: {bare:?}"
    );
    for (name, probe) in [
        (
            "leading whitespace",
            FakeExec::stdout("stop-probe", " LIVE 0\n"),
        ),
        (
            "decorated line",
            FakeExec::stdout("stop-probe", "[1] LIVE 0\n"),
        ),
        ("probe read failure", FakeExec::status("stop-probe", 5)),
        ("probe crashed", FakeExec::status("stop-probe", 2)),
        ("probe cannot run", FakeExec::timed_out("stop-probe")),
    ] {
        let outcome = run_tests_with_probe("rc:1:0\ndone:1:0\ntimeout:0\npgid:1:42\n", probe);
        assert_eq!(
            outcome.interrupted,
            Some(Interrupted::StopUnconfirmed),
            "{name} must not be reported as a normal exit: {outcome:?}"
        );
        assert!(!outcome.ok, "{name}");
    }
}

#[test]
fn a_marker_line_without_a_usable_value_is_unknown_not_a_normal_exit() {
    // `timeout:` with an empty value cannot mean "no timer", and a marker line
    // that is missing or empty means the collection was cut off: guessing would
    // turn an unreadable arbitration into a success.
    for (name, markers) in [
        ("empty timeout", "rc:1:0\ndone:1:0\ntimeout:\npgid:1:42\n"),
        ("junk timeout", "rc:1:0\ndone:1:0\ntimeout:yes\npgid:1:42\n"),
        ("missing timeout line", "rc:1:0\ndone:1:0\npgid:1:42\n"),
        ("empty rc value", "rc:1:\ndone:1:0\ntimeout:0\npgid:1:42\n"),
        (
            "empty done value",
            "rc:1:0\ndone:1:\ntimeout:0\npgid:1:42\n",
        ),
        ("empty pgid value", "rc:1:0\ndone:1:0\ntimeout:0\npgid:1:\n"),
        ("missing rc line", "done:1:0\ntimeout:0\npgid:1:42\n"),
        ("missing done line", "rc:1:0\ntimeout:0\npgid:1:42\n"),
        ("missing pgid line", "rc:1:0\ndone:1:0\ntimeout:0\n"),
    ] {
        let outcome = run_tests_with(markers, "LIVE 0\n");
        assert_eq!(
            outcome.interrupted,
            Some(Interrupted::StopUnconfirmed),
            "{name} must not be reported as a normal exit: {outcome:?}"
        );
        assert!(!outcome.ok, "{name}");
    }
    // Positive control: all four lines present with usable values.
    let complete = run_tests_with("rc:1:0\ndone:1:0\ntimeout:0\npgid:1:42\n", "LIVE 0\n");
    assert!(complete.ok, "{complete:?}");
    assert_eq!(complete.interrupted, None);
}

#[test]
fn a_write_that_runs_out_of_the_agent_deadline_is_a_budget_timeout() {
    let runner = FakeRunner::ready()
        .with_exec(FakeExec::stdout("realpath", "/workspace/repo/a.txt\n"))
        .with_write_failure(WriteFileFailure::TimedOut);
    let mut tools = executor(&runner, config(1000, 1000, 30));
    let deadline = Instant::now() + Duration::from_millis(250);
    let outcome = tools.execute(
        &call("write_file", json!({"path": "a.txt", "content": "hello"})),
        deadline,
    );
    assert!(!outcome.ok, "{outcome:?}");
    assert_eq!(
        outcome.interrupted,
        Some(Interrupted::BudgetTimeout),
        "the remaining wall clock, not the tool timeout, ended the write: {outcome:?}"
    );
    assert!(outcome.fatal.is_none(), "{outcome:?}");
}

#[test]
fn a_write_that_runs_out_of_the_tool_timeout_is_not_a_budget_timeout() {
    let runner = FakeRunner::ready()
        .with_exec(FakeExec::stdout("realpath", "/workspace/repo/a.txt\n"))
        .with_write_failure(WriteFileFailure::TimedOut);
    let mut tools = executor(&runner, config(1000, 1000, 1));
    let deadline = Instant::now() + Duration::from_secs(30);
    let outcome = tools.execute(
        &call("write_file", json!({"path": "a.txt", "content": "hello"})),
        deadline,
    );
    assert!(!outcome.ok, "{outcome:?}");
    assert_eq!(outcome.interrupted, Some(Interrupted::StopUnconfirmed));
}

#[test]
fn the_wrapper_entry_point_maps_every_unconfirmable_row_to_stop() {
    // Rows 3, 7, 9, 10 and 11 of model-tools §3.5 reached through `execute`.
    for (name, markers, probe) in [
        (
            "row 3: no .rc",
            "rc:0:\ndone:0:\ntimeout:0\npgid:0:\n",
            "LIVE 0\n",
        ),
        (
            "row 7: returned but alive",
            "rc:1:0\ndone:1:0\ntimeout:0\npgid:1:42\n",
            "LIVE 2\n",
        ),
        (
            "row 9: timer fired without 137",
            "rc:1:0\ndone:0:\ntimeout:1\npgid:1:42\n",
            "LIVE 0\n",
        ),
        (
            "row 9: timer fired, invalid group",
            "rc:1:137\ndone:0:\ntimeout:1\npgid:1:0\n",
            "LIVE 0\n",
        ),
        (
            "row 10: external stop",
            "rc:1:0\ndone:0:\ntimeout:0\npgid:1:42\n",
            "LIVE 0\n",
        ),
        (
            "row 11: both markers",
            "rc:1:137\ndone:1:0\ntimeout:1\npgid:1:42\n",
            "LIVE 0\n",
        ),
        (
            "row 3: corrupt completion marker",
            "rc:1:0\ndone:1:\ntimeout:0\npgid:1:42\n",
            "LIVE 0\n",
        ),
    ] {
        let outcome = run_tests_with(markers, probe);
        assert_eq!(
            outcome.interrupted,
            Some(Interrupted::StopUnconfirmed),
            "{name} must not be reported as a normal exit: {outcome:?}"
        );
        assert!(!outcome.ok, "{name}");
        assert_eq!(
            outcome.fatal.as_ref().and_then(|error| error.code),
            Some(ErrorCode::ToolEnvironment),
            "{name}"
        );
    }
    let contradiction = run_tests_with("rc:1:137\ndone:1:0\ntimeout:1\npgid:1:42\n", "LIVE 0\n");
    assert!(
        contradiction
            .warnings
            .iter()
            .any(|warning| warning.contains("arbitration")),
        "row 11 must warn about the broken arbitration: {contradiction:?}"
    );
}

#[test]
fn the_write_tool_uses_the_agent_deadline() {
    let runner =
        FakeRunner::ready().with_exec(FakeExec::stdout("realpath", "/workspace/repo/a.txt\n"));
    let mut tools = executor(&runner, config(1000, 1000, 30));
    let deadline = Instant::now() + Duration::from_secs(2);
    let outcome = tools.execute(
        &call("write_file", json!({"path": "a.txt", "content": "hello"})),
        deadline,
    );
    assert!(outcome.ok, "{outcome:?}");
    let writes = runner.written_files();
    assert_eq!(writes.len(), 1);
    let budget = writes[0].timeout;
    assert!(
        budget <= Duration::from_secs(2),
        "the write must use the agent deadline, not the 30 s tool cap: {budget:?}"
    );
    assert!(budget > Duration::from_millis(500), "{budget:?}");
}
