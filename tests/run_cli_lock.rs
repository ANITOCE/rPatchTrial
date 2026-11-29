//! T031: two real CLI processes share one records root.

use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_rpatchtrial");

fn spawn(records: &Path, config: &str, script: &str) -> Child {
    Command::new(BIN)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "run",
            "--task",
            "tasks/shipping-threshold/task.json",
            "--config",
            config,
            "--records-dir",
            records.to_str().unwrap(),
            "--model-script",
            script,
            "--json",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rpatchtrial")
}

fn wait_for(path: &Path, deadline: Duration) -> bool {
    let started = Instant::now();
    while started.elapsed() < deadline {
        if path.exists() {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    false
}

fn records(records: &Path) -> Vec<Value> {
    let mut values = Vec::new();
    for entry in fs::read_dir(records).expect("records dir").flatten() {
        let path = entry.path().join("run.json");
        if path.is_file() {
            values.push(serde_json::from_slice(&fs::read(path).unwrap()).unwrap());
        }
    }
    values
}

#[test]
fn concurrent_runs_are_rejected_at_the_root_lock_and_recover_after_release() {
    let temp = TempDir::new().unwrap();
    let records_dir = temp.path();
    let slow_config = "tasks/shipping-threshold/fixtures/run-config.wallclock1.json";
    let slow_script = "tasks/shipping-threshold/fixtures/agent-scripts/slow.json";

    let first = spawn(records_dir, slow_config, slow_script);
    assert!(
        wait_for(&records_dir.join(".run.lock"), Duration::from_secs(30)),
        "the first run never acquired the lock"
    );

    let second = spawn(records_dir, slow_config, slow_script);
    let second_output = second.wait_with_output().expect("second run completes");
    assert_eq!(second_output.status.code(), Some(2));
    let second_record: Value = serde_json::from_slice(&second_output.stdout).expect("record");
    assert_eq!(second_record["endReason"], "input-failure");
    assert_eq!(second_record["error"]["stage"], "internal");
    assert_eq!(second_record["error"]["code"], "record-lock-conflict");
    assert_eq!(second_record["requests"], serde_json::json!([]));
    assert_eq!(second_record["tools"], serde_json::json!([]));
    assert_eq!(second_record["cleanup"]["attempted"], false);
    assert!(second_record["task"].is_null());

    let first_output = first.wait_with_output().expect("first run completes");
    assert_eq!(first_output.status.code(), Some(3));
    let first_record: Value = serde_json::from_slice(&first_output.stdout).expect("record");
    assert_eq!(first_record["endReason"], "budget-exhausted");
    assert!(!first_record["requests"].as_array().unwrap().is_empty());
    assert_eq!(first_record["cleanup"]["verified"], true);

    let content_script = temp.path().join("content.json");
    fs::write(
        &content_script,
        b"{\"schemaVersion\":1,\"steps\":[{\"respond\":{\"content\":\"done\"}}]}",
    )
    .unwrap();
    let third = spawn(
        records_dir,
        "tasks/shipping-threshold/run-config.example.json",
        content_script.to_str().unwrap(),
    )
    .wait_with_output()
    .expect("third run completes");
    assert_eq!(
        third.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&third.stderr)
    );
    let all = records(records_dir);
    assert_eq!(all.len(), 3);
    assert!(all
        .iter()
        .any(|record| record["endReason"] == "ended-without-candidate"));
}
