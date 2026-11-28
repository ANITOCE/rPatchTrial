use std::time::{Duration, Instant};

use rpatchtrial::agent_tools::{
    container_path, truncate_output, validate_path, ContainerToolExecutor, Interrupted, ToolError,
    ToolExecutor,
};
use rpatchtrial::docker::{FakeExec, FakeRunner, WriteFileFailure};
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
        PRE,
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
