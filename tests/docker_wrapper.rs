//! T033: replay the final run_tests wrapper in the fixed image.

use std::time::Duration;

use rpatchtrial::agent_tools::{ContainerToolExecutor, Interrupted, ToolExecutor};
use rpatchtrial::docker::{self, ContainerRunner, ContainerSpec, DockerCli, TimeoutPhase};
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

    let invalid = runner
        .exec(
            &container,
            &[
                "sh".to_string(),
                "-c".to_string(),
                r#"
pg=$1
[ -n "$pg" ] || exit 4
case "$pg" in *[!0-9]*|0*) exit 4 ;; esac
printf "LIVE 0\n"
"#
                .to_string(),
                "stop-probe".to_string(),
                "0".to_string(),
            ],
            Duration::from_secs(10),
        )
        .expect("probe command");
    println!(
        "invalid pgid: status={} stdout={:?}",
        invalid.status, invalid.stdout
    );
    assert_eq!(invalid.status, 4);
    assert!(!invalid.stdout.contains("LIVE"));

    runner.remove(&container).expect("remove container");
}
