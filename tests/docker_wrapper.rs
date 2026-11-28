//! T033: replay the final run_tests wrapper in the fixed image.

use std::time::Duration;

use rpatchtrial::agent_tools::{ContainerToolExecutor, Interrupted, ToolExecutor};
use rpatchtrial::docker::{
    self, ContainerId, ContainerRunner, ContainerSpec, DockerCli, TimeoutPhase,
};
use rpatchtrial::model::ToolCall;
use rpatchtrial::run_config::{parse_config, ResolvedConfig};
use rpatchtrial::task::Budgets;
use serde_json::json;
use std::time::Instant;

const IMAGE: &str =
    "rust:1.91.1@sha256:867f1d1162913c401378a8504fb17fe2032c760dc316448766f150a130204aad";

fn config(command: &[&str], tool_timeout: u64) -> ResolvedConfig {
    parse_config(
        json!({
            "schemaVersion": 1,
            "model": {"provider": "deepseek", "id": "deepseek-flash", "baseUrl": "https://api.deepseek.com"},
            "limits": {"wallClockSeconds": 120, "maxModelRequests": 5, "toolTimeoutSeconds": tool_timeout},
            "developmentTests": {
                "command": command,
                "workdir": "/workspace/repo",
                "timeoutSeconds": tool_timeout
            }
        })
        .to_string()
        .as_bytes(),
        &Budgets {
            agent_wall_clock_seconds: 120,
            max_model_requests: 5,
        },
    )
    .expect("config")
}

fn call() -> ToolCall {
    ToolCall {
        id: "call-1".to_string(),
        name: "run_tests".to_string(),
        arguments: "{}".to_string(),
    }
}

#[test]
#[ignore]
fn wrapper_controls_in_the_fixed_image() {
    let runner = DockerCli::new();
    let container = runner
        .start(&ContainerSpec::new(IMAGE))
        .expect("container starts");
    docker::wait_ready(
        &runner,
        &container,
        docker::timeout_for(TimeoutPhase::Readiness),
    )
    .expect("container ready");
    runner
        .exec(
            &container,
            &[
                "sh".to_string(),
                "-c".to_string(),
                "mkdir -p /workspace/repo".to_string(),
            ],
            Duration::from_secs(10),
        )
        .expect("workspace");

    let mut normal = ContainerToolExecutor::new(
        &runner,
        container.clone(),
        config(&["sh", "-c", "echo ok"], 5),
    );
    let outcome = normal.execute(&call(), Instant::now() + Duration::from_secs(30));
    println!(
        "normal: {:?} exit={:?} interrupted={:?}",
        outcome.ok, outcome.exit_code, outcome.interrupted
    );
    assert!(outcome.ok);
    assert_eq!(outcome.exit_code, Some(0));
    assert_eq!(outcome.interrupted, None);

    let mut ninety = ContainerToolExecutor::new(
        &runner,
        container.clone(),
        config(&["sh", "-c", "exit 90"], 5),
    );
    let outcome = ninety.execute(&call(), Instant::now() + Duration::from_secs(30));
    println!(
        "natural 90: ok={:?} exit={:?} interrupted={:?}",
        outcome.ok, outcome.exit_code, outcome.interrupted
    );
    assert!(outcome.ok);
    assert_eq!(outcome.exit_code, Some(90));
    assert_eq!(outcome.interrupted, None);
    assert_eq!(outcome.fatal, None);

    let mut timeout = ContainerToolExecutor::new(
        &runner,
        container.clone(),
        config(&["sh", "-c", "sleep 30 & sleep 30"], 1),
    );
    let outcome = timeout.execute(&call(), Instant::now() + Duration::from_secs(30));
    println!(
        "timeout: ok={:?} exit={:?} interrupted={:?}",
        outcome.ok, outcome.exit_code, outcome.interrupted
    );
    assert_eq!(outcome.interrupted, Some(Interrupted::ToolTimeout));
    assert_eq!(outcome.exit_code, Some(137));

    let mut detached = ContainerToolExecutor::new(
        &runner,
        container.clone(),
        config(&["sh", "-c", "sleep 30 & exit 0"], 5),
    );
    let outcome = detached.execute(&call(), Instant::now() + Duration::from_secs(30));
    println!(
        "detached child: ok={:?} exit={:?} interrupted={:?}",
        outcome.ok, outcome.exit_code, outcome.interrupted
    );
    assert!(outcome.ok);
    assert_eq!(outcome.exit_code, Some(0));
    assert_eq!(outcome.interrupted, None);

    let probe = |pgid: &str| {
        runner
            .exec(
                &container,
                &[
                    "sh".to_string(),
                    "-c".to_string(),
                    rpatchtrial::agent_tools::stop_probe_script().to_string(),
                    "stop-probe".to_string(),
                    pgid.to_string(),
                ],
                Duration::from_secs(10),
            )
            .expect("probe command")
    };

    let invalid = probe("0");
    println!(
        "invalid pgid: status={} stdout={:?}",
        invalid.status, invalid.stdout
    );
    assert_eq!(invalid.status, 4);
    assert!(!invalid.stdout.contains("LIVE"));

    let live = runner
        .exec(
            &container,
            &[
                "sh".to_string(),
                "-c".to_string(),
                "setsid sh -c 'sleep 30' >/dev/null 2>&1 & echo $!".to_string(),
            ],
            Duration::from_secs(10),
        )
        .expect("spawn group");
    let pgid = live.stdout.trim().to_string();
    let mut live_report = probe(&pgid);
    for _ in 0..10 {
        if live_report.stdout.trim().starts_with("LIVE ") && live_report.stdout.trim() != "LIVE 0" {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        live_report = probe(&pgid);
    }
    println!(
        "live group: pgid={pgid} status={} stdout={:?}",
        live_report.status, live_report.stdout
    );
    assert_eq!(live_report.status, 0);
    assert!(
        live_report.stdout.trim().starts_with("LIVE ") && live_report.stdout.trim() != "LIVE 0",
        "{live_report:?}"
    );

    runner
        .exec(
            &container,
            &[
                "sh".to_string(),
                "-c".to_string(),
                "kill -KILL -\"$1\"".to_string(),
                "sh".to_string(),
                pgid.clone(),
            ],
            Duration::from_secs(10),
        )
        .expect("kill group");
    let mut stopped = probe(&pgid);
    for _ in 0..20 {
        if stopped.stdout.trim() == "LIVE 0" {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        stopped = probe(&pgid);
    }
    println!(
        "stopped group: status={} stdout={:?}",
        stopped.status, stopped.stdout
    );
    assert_eq!(stopped.status, 0);
    assert_eq!(stopped.stdout.trim(), "LIVE 0");

    let newline = runner
        .exec(
            &container,
            &[
                "sh".to_string(),
                "-c".to_string(),
                "setsid python3 -c 'import ctypes,time; ctypes.CDLL(None).prctl(15, ctypes.c_char_p(b\"a\\nb\"), 0, 0, 0); time.sleep(30)' >/dev/null 2>&1 & echo $!"
                    .to_string(),
            ],
            Duration::from_secs(10),
        )
        .expect("spawn newline group");
    let newline_pgid = newline.stdout.trim().to_string();
    let mut newline_report = probe(&newline_pgid);
    for _ in 0..10 {
        if newline_report.stdout.trim().starts_with("LIVE ")
            && newline_report.stdout.trim() != "LIVE 0"
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        newline_report = probe(&newline_pgid);
    }
    println!(
        "newline comm: pgid={newline_pgid} status={} stdout={:?}",
        newline_report.status, newline_report.stdout
    );
    assert_eq!(newline_report.status, 0);
    assert!(
        newline_report.stdout.trim().starts_with("LIVE ")
            && newline_report.stdout.trim() != "LIVE 0",
        "the complete-stat parser must see the live process: {newline_report:?}"
    );
    runner
        .exec(
            &container,
            &[
                "sh".to_string(),
                "-c".to_string(),
                "kill -KILL -\"$1\"".to_string(),
                "sh".to_string(),
                newline_pgid,
            ],
            Duration::from_secs(10),
        )
        .expect("kill newline group");

    replay_wrapper_boundaries(&runner, &container);

    runner.remove(&container).expect("remove container");
}

/// Reads one marker file, returning `absent` when it does not exist.
fn marker(runner: &DockerCli, container: &ContainerId, path: &str) -> String {
    let output = runner
        .exec(
            container,
            &[
                "sh".to_string(),
                "-c".to_string(),
                "if [ -e \"$1\" ]; then cat -- \"$1\"; else printf absent; fi".to_string(),
                "sh".to_string(),
                path.to_string(),
            ],
            Duration::from_secs(10),
        )
        .expect("read marker");
    output.stdout.trim().to_string()
}

fn run_wrapper(
    runner: &DockerCli,
    container: &ContainerId,
    seq: &str,
    limit: &str,
    command: &[&str],
    pre_create: Option<&str>,
) -> i32 {
    if let Some(path) = pre_create {
        runner
            .exec(
                container,
                &[
                    "sh".to_string(),
                    "-c".to_string(),
                    "mkdir -p -- \"$1\"".to_string(),
                    "sh".to_string(),
                    path.to_string(),
                ],
                Duration::from_secs(10),
            )
            .expect("pre-create");
    }
    let (outer, inner) = rpatchtrial::agent_tools::run_tests_scripts();
    let mut argv = vec![
        "sh".to_string(),
        "-c".to_string(),
        outer.to_string(),
        "sh".to_string(),
        format!("/tmp/{seq}.rc"),
        format!("/tmp/{seq}.done"),
        format!("/tmp/{seq}.pgid"),
        format!("/tmp/{seq}.timeout"),
        format!("/tmp/{seq}.state"),
        limit.to_string(),
        inner.to_string(),
        "sh".to_string(),
        "-c".to_string(),
        "cd \"$1\" || exit 126; shift; exec \"$@\"".to_string(),
        "sh".to_string(),
        "/workspace/repo".to_string(),
    ];
    argv.extend(command.iter().map(|part| part.to_string()));
    runner
        .exec(container, &argv, Duration::from_secs(60))
        .expect("wrapper run")
        .status
}

/// T033: every reproducible boundary of the candidate's own wrapper scripts,
/// not a private copy. The remaining rows (`.rc` unreadable, `/proc` not
/// readable) are covered by the judgement-table unit test.
fn replay_wrapper_boundaries(runner: &DockerCli, container: &ContainerId) {
    let status = run_wrapper(runner, container, "b1", "5s", &["echo", "ok"], None);
    println!(
        "row6 normal: status={status} rc={} done={} timeout={}",
        marker(runner, container, "/tmp/b1.rc"),
        marker(runner, container, "/tmp/b1.done"),
        marker(runner, container, "/tmp/b1.timeout"),
    );
    assert_eq!(status, 0);
    assert_eq!(marker(runner, container, "/tmp/b1.done"), "0");
    assert_eq!(marker(runner, container, "/tmp/b1.timeout"), "absent");
    assert_eq!(marker(runner, container, "/tmp/b1.rc"), "0");

    // An unusable limit must not make the watchdog fire.
    let status = run_wrapper(runner, container, "b2", "abc", &["echo", "ok"], None);
    println!(
        "row6 early timer failure: status={status} done={} timeout={}",
        marker(runner, container, "/tmp/b2.done"),
        marker(runner, container, "/tmp/b2.timeout"),
    );
    assert_eq!(status, 0);
    assert_eq!(marker(runner, container, "/tmp/b2.done"), "0");
    assert_eq!(marker(runner, container, "/tmp/b2.timeout"), "absent");

    let status = run_wrapper(
        runner,
        container,
        "b3",
        "1s",
        &["sh", "-c", "sleep 30 & sleep 30"],
        None,
    );
    println!(
        "row8 timeout: status={status} rc={} done={} timeout={}",
        marker(runner, container, "/tmp/b3.rc"),
        marker(runner, container, "/tmp/b3.done"),
        marker(runner, container, "/tmp/b3.timeout"),
    );
    assert_eq!(status, 0);
    assert_eq!(marker(runner, container, "/tmp/b3.rc"), "137");
    assert_eq!(marker(runner, container, "/tmp/b3.done"), "absent");
    assert!(marker(runner, container, "/tmp/b3.timeout").contains("fired"));

    // The command itself steals the arbitration directory, so the completion
    // marker can never be written: 137 without a timer marker.
    let status = run_wrapper(
        runner,
        container,
        "b4",
        "5s",
        &["sh", "-c", "mkdir -p /tmp/b4.state; exit 0"],
        None,
    );
    println!(
        "row10 arbitration lost: status={status} rc={} done={} timeout={}",
        marker(runner, container, "/tmp/b4.rc"),
        marker(runner, container, "/tmp/b4.done"),
        marker(runner, container, "/tmp/b4.timeout"),
    );
    assert_eq!(status, 0);
    assert_eq!(marker(runner, container, "/tmp/b4.rc"), "137");
    assert_eq!(marker(runner, container, "/tmp/b4.done"), "absent");
    assert_eq!(marker(runner, container, "/tmp/b4.timeout"), "absent");

    // A `.rc` path that cannot be cleared makes the outer wrapper give up
    // before the command runs (`rm -f` over a directory fails).
    let status = run_wrapper(
        runner,
        container,
        "b5",
        "5s",
        &["echo", "ok"],
        Some("/tmp/b5.rc"),
    );
    println!(
        "row1 outer failure: status={status} done={}",
        marker(runner, container, "/tmp/b5.done"),
    );
    assert!(matches!(status, 90 | 91), "outer failure code {status}");
    assert_eq!(marker(runner, container, "/tmp/b5.done"), "absent");

    let status = run_wrapper(
        runner,
        container,
        "b6",
        "5s",
        &["definitely-not-a-command"],
        None,
    );
    println!(
        "row5 command missing: status={status} done={}",
        marker(runner, container, "/tmp/b6.done"),
    );
    assert_eq!(status, 0);
    assert_eq!(marker(runner, container, "/tmp/b6.done"), "127");

    // Killing the group from inside leaves neither marker behind.
    let status = run_wrapper(
        runner,
        container,
        "b7",
        "30s",
        &["sh", "-c", "kill -KILL -0"],
        None,
    );
    println!(
        "row10 external stop: status={status} rc={} done={} timeout={}",
        marker(runner, container, "/tmp/b7.rc"),
        marker(runner, container, "/tmp/b7.done"),
        marker(runner, container, "/tmp/b7.timeout"),
    );
    assert_eq!(status, 0);
    assert_eq!(marker(runner, container, "/tmp/b7.done"), "absent");
    assert_eq!(marker(runner, container, "/tmp/b7.timeout"), "absent");
    assert_eq!(marker(runner, container, "/tmp/b7.rc"), "137");
}
