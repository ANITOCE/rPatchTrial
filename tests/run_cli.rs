use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use rpatchtrial::cli::{run_args, CommandOutput};
use rpatchtrial::digest::sha256_digest;
use rpatchtrial::docker::{FakeExec, FakeRunner, ImageInspect, PLATFORM_LINUX_AMD64};
use rpatchtrial::run_record::RunRecord;
use serde_json::{json, Value};
use tempfile::TempDir;

const PRE: &str = "c1ee7f8237998c7008d629ca991e26b7b22b71b5";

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

fn runner() -> FakeRunner {
    FakeRunner::ready()
        .with_image(task_image())
        .with_exec(FakeExec::success("for c in"))
        .with_exec(FakeExec::status("problem.md 65537", 3))
        .with_exec(FakeExec::stdout(
            "/workspace/repo/shipping.py 65537",
            "current source\n",
        ))
        .with_exec(FakeExec::stdout_once("rev-parse HEAD", format!("{PRE}\n")))
}

fn write_config(temp: &TempDir, base_url: &str, key_env: &str) -> PathBuf {
    let value = json!({
        "schemaVersion": 1,
        "model": {
            "provider": "deepseek",
            "id": "deepseek-flash",
            "baseUrl": base_url,
            "apiKeyEnv": key_env
        },
        "limits": {"wallClockSeconds": 60, "maxModelRequests": 5},
        "developmentTests": {"command": ["python3", "-B", "-m", "unittest"], "timeoutSeconds": 30}
    });
    let path = temp.path().join("run-config.json");
    fs::write(&path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    path
}

fn cli(args: &[&str], runner: &dyn rpatchtrial::docker::ContainerRunner) -> CommandOutput {
    let mut full = vec!["rpatchtrial"];
    full.extend_from_slice(args);
    run_args(full, runner)
}

fn scan_for(root: &std::path::Path, needle: &str) -> usize {
    let mut count = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(bytes) = fs::read(&path) {
                count += String::from_utf8_lossy(&bytes).matches(needle).count();
            }
        }
    }
    count
}

#[test]
fn missing_credential_exits_64_without_creating_a_record() {
    let temp = TempDir::new().unwrap();
    let records = temp.path().join("runs");
    fs::create_dir_all(&records).unwrap();
    let config = write_config(&temp, "https://api.deepseek.com", "RPT_UNSET_KEY_XYZ");
    std::env::remove_var("RPT_UNSET_KEY_XYZ");
    let output = cli(
        &[
            "run",
            "--task",
            path("tasks/shipping-threshold/task.json").to_str().unwrap(),
            "--config",
            config.to_str().unwrap(),
            "--records-dir",
            records.to_str().unwrap(),
        ],
        // A matching image so the run reaches the credential step (CLI §2
        // order: image preflight is step 5, the credential is step 6).
        &runner(),
    );
    assert_eq!(output.exit_code, 64, "{}", output.stderr);
    assert_eq!(fs::read_dir(&records).unwrap().count(), 0);
}

#[test]
fn the_run_root_lock_is_reported_before_a_missing_credential() {
    // CLI §2 checks the run root (3) before the credential (6), so a lock
    // conflict must produce its record even when the key is also missing.
    let temp = TempDir::new().unwrap();
    let records = temp.path().join("runs");
    fs::create_dir_all(&records).unwrap();
    fs::write(records.join(".run.lock"), "pid=1\n").unwrap();
    let config = write_config(&temp, "https://api.deepseek.com", "RPT_UNSET_KEY_XYZ");
    std::env::remove_var("RPT_UNSET_KEY_XYZ");
    let output = cli(
        &[
            "run",
            "--task",
            path("tasks/shipping-threshold/task.json").to_str().unwrap(),
            "--config",
            config.to_str().unwrap(),
            "--records-dir",
            records.to_str().unwrap(),
        ],
        &FakeRunner::ready(),
    );
    assert_eq!(output.exit_code, 2, "{}", output.stderr);
    let run_dir = fs::read_dir(&records)
        .unwrap()
        .filter_map(Result::ok)
        .find(|entry| entry.path().join("run.json").is_file())
        .expect("the lock conflict must write a record");
    let record: Value =
        serde_json::from_slice(&fs::read(run_dir.path().join("run.json")).unwrap()).unwrap();
    assert_eq!(record["endReason"], "input-failure");
    assert_eq!(record["error"]["code"], "record-lock-conflict");
}

#[test]
fn an_undecodable_problem_statement_is_recorded_before_a_missing_credential() {
    // The problem statement belongs to the task input, so its failure must be
    // recorded in both modes even when the credential is also missing.
    let temp = TempDir::new().unwrap();
    let problem = temp.path().join("problem.md");
    fs::write(&problem, [0x23, 0x20, 0xff, 0xfe, 0x0a]).unwrap();
    let mut value: Value =
        serde_json::from_slice(&fs::read(path("tasks/shipping-threshold/task.json")).unwrap())
            .unwrap();
    value["problemStatement"] = json!(problem.to_string_lossy());
    value["baseline"]["repository"] =
        json!(path("target/sample-repos/shipping-threshold").to_string_lossy());
    value["grading"]["materialsDir"] =
        json!(path("tasks/shipping-threshold/grading").to_string_lossy());
    let task = temp.path().join("task.json");
    fs::write(&task, serde_json::to_vec(&value).unwrap()).unwrap();
    let records = temp.path().join("runs");
    let config = write_config(&temp, "https://api.deepseek.com", "RPT_UNSET_KEY_XYZ");
    std::env::remove_var("RPT_UNSET_KEY_XYZ");
    let output = cli(
        &[
            "run",
            "--task",
            task.to_str().unwrap(),
            "--config",
            config.to_str().unwrap(),
            "--records-dir",
            records.to_str().unwrap(),
        ],
        &runner(),
    );
    assert_eq!(output.exit_code, 2, "{}", output.stderr);
    let run_dir = fs::read_dir(&records)
        .unwrap()
        .filter_map(Result::ok)
        .find(|entry| entry.path().join("run.json").is_file())
        .expect("the task failure must be recorded");
    let record: Value =
        serde_json::from_slice(&fs::read(run_dir.path().join("run.json")).unwrap()).unwrap();
    assert_eq!(record["endReason"], "input-failure");
    assert_eq!(record["error"]["stage"], "task-input");
    assert_eq!(record["error"]["code"], "anchor-invalid");
    assert!(record["cleanup"]["attempted"] == json!(false));
}

#[test]
fn a_script_with_an_empty_tool_name_is_a_usage_error() {
    let temp = TempDir::new().unwrap();
    let script = temp.path().join("empty-name.json");
    fs::write(
        &script,
        br#"{"schemaVersion":1,"steps":[{"respond":{"toolCalls":[{"name":"  ","arguments":{}}]}}]}"#,
    )
    .unwrap();
    let records = temp.path().join("runs");
    let runner = runner();
    let output = cli(
        &[
            "run",
            "--task",
            path("tasks/shipping-threshold/task.json").to_str().unwrap(),
            "--config",
            path("tasks/shipping-threshold/run-config.example.json")
                .to_str()
                .unwrap(),
            "--records-dir",
            records.to_str().unwrap(),
            "--model-script",
            script.to_str().unwrap(),
        ],
        &runner,
    );
    assert_eq!(output.exit_code, 64, "{}", output.stderr);
    assert!(!records.exists(), "no record directory may be created");
    assert!(runner.exec_commands().is_empty(), "no container work");
}

#[test]
fn an_image_preflight_failure_is_recorded_before_a_missing_credential() {
    // CLI §2 step 5 validates the image with the task, so a mismatched digest
    // must produce its record even when the credential is also missing.
    let temp = TempDir::new().unwrap();
    let mut value: Value =
        serde_json::from_slice(&fs::read(path("tasks/shipping-threshold/task.json")).unwrap())
            .unwrap();
    value["problemStatement"] =
        json!(path("tasks/shipping-threshold/problem.md").to_string_lossy());
    value["baseline"]["repository"] =
        json!(path("target/sample-repos/shipping-threshold").to_string_lossy());
    value["grading"]["materialsDir"] =
        json!(path("tasks/shipping-threshold/grading").to_string_lossy());
    value["image"]["digest"] = json!(format!("sha256:{}", "1".repeat(64)));
    let task = temp.path().join("task.json");
    fs::write(&task, serde_json::to_vec(&value).unwrap()).unwrap();
    let records = temp.path().join("runs");
    let config = write_config(&temp, "https://api.deepseek.com", "RPT_UNSET_KEY_XYZ");
    std::env::remove_var("RPT_UNSET_KEY_XYZ");
    let runner = runner();
    let output = cli(
        &[
            "run",
            "--task",
            task.to_str().unwrap(),
            "--config",
            config.to_str().unwrap(),
            "--records-dir",
            records.to_str().unwrap(),
        ],
        &runner,
    );
    assert_eq!(output.exit_code, 2, "{}", output.stderr);
    let run_dir = fs::read_dir(&records)
        .unwrap()
        .filter_map(Result::ok)
        .find(|entry| entry.path().join("run.json").is_file())
        .expect("the image failure must be recorded");
    let record: Value =
        serde_json::from_slice(&fs::read(run_dir.path().join("run.json")).unwrap()).unwrap();
    assert_eq!(record["endReason"], "input-failure");
    assert_eq!(record["error"]["stage"], "environment");
    assert_eq!(record["error"]["code"], "image-unavailable");
    assert!(runner.exec_commands().is_empty(), "no container may start");
}

#[test]
fn thinking_mode_is_rejected_as_usage_error() {
    let temp = TempDir::new().unwrap();
    let records = temp.path().join("runs");
    let output = cli(
        &[
            "run",
            "--task",
            path("tasks/shipping-threshold/task.json").to_str().unwrap(),
            "--config",
            path("tasks/shipping-threshold/fixtures/run-config.thinking-enabled.json")
                .to_str()
                .unwrap(),
            "--records-dir",
            records.to_str().unwrap(),
            "--model-script",
            path("tasks/shipping-threshold/fixtures/agent-scripts/no-commit.json")
                .to_str()
                .unwrap(),
        ],
        &FakeRunner::ready(),
    );
    assert_eq!(output.exit_code, 64, "{}", output.stderr);
    assert!(!records.join(".run.lock").exists());
}

#[test]
fn json_output_is_exactly_one_run_record() {
    let temp = TempDir::new().unwrap();
    let script = temp.path().join("content.json");
    fs::write(
        &script,
        b"{\"schemaVersion\":1,\"steps\":[{\"respond\":{\"content\":\"done\"}}]}",
    )
    .unwrap();
    let output = cli(
        &[
            "run",
            "--task",
            path("tasks/shipping-threshold/task.json").to_str().unwrap(),
            "--config",
            path("tasks/shipping-threshold/run-config.example.json")
                .to_str()
                .unwrap(),
            "--records-dir",
            temp.path().join("runs").to_str().unwrap(),
            "--model-script",
            script.to_str().unwrap(),
            "--json",
        ],
        &runner(),
    );
    assert_eq!(output.exit_code, 3, "{}", output.stderr);
    let record = RunRecord::from_json_bytes(output.stdout.as_bytes()).expect("one run record");
    assert_eq!(
        record.end_reason,
        rpatchtrial::run_record::EndReason::EndedWithoutCandidate
    );
    assert_eq!(record.requests.len(), 1);
    let summary = cli(
        &[
            "run",
            "--task",
            path("tasks/shipping-threshold/task.json").to_str().unwrap(),
            "--config",
            path("tasks/shipping-threshold/run-config.example.json")
                .to_str()
                .unwrap(),
            "--records-dir",
            temp.path().join("runs2").to_str().unwrap(),
            "--model-script",
            script.to_str().unwrap(),
        ],
        &runner(),
    );
    assert_eq!(summary.exit_code, 3);
    assert!(summary.stdout.contains("candidate: (none)"));
    assert!(summary.stdout.contains("end: ended-without-candidate"));
}

#[derive(Debug)]
struct Captured {
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn chat_stub() -> (String, mpsc::Receiver<Captured>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for index in 0..2 {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let read = stream.read(&mut chunk).expect("read");
                buffer.extend_from_slice(&chunk[..read]);
                if let Some(position) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buffer[..position]).into_owned();
                    let length = head
                        .lines()
                        .find_map(|line| {
                            let (key, value) = line.split_once(':')?;
                            key.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    let mut all = buffer.clone();
                    while all.len() < position + 4 + length {
                        let read = stream.read(&mut chunk).expect("body");
                        if read == 0 {
                            break;
                        }
                        all.extend_from_slice(&chunk[..read]);
                    }
                    let headers = head
                        .lines()
                        .skip(1)
                        .filter_map(|line| line.split_once(':'))
                        .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
                        .collect();
                    sender
                        .send(Captured {
                            headers,
                            body: all[position + 4..].to_vec(),
                        })
                        .unwrap();
                    let response = if index == 0 {
                        json!({
                            "choices": [{
                                "message": {
                                    "content": null,
                                    "tool_calls": [{
                                        "id": "call-1",
                                        "type": "function",
                                        "function": {"name": "read_file", "arguments": "{\"path\":\"shipping.py\"}"}
                                    }]
                                },
                                "finish_reason": "tool_calls"
                            }]
                        })
                    } else {
                        json!({
                            "choices": [{
                                "message": {"content": "done"},
                                "finish_reason": "stop"
                            }]
                        })
                    };
                    let body = response.to_string();
                    let payload = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(payload.as_bytes()).unwrap();
                    break;
                }
            }
        }
    });
    (format!("http://{address}"), receiver)
}

#[test]
fn sentinel_never_persisted() {
    let sentinel = "rpt-sentinel-4c1d8e";
    let key_env = "RPT_STUB_API_KEY";
    std::env::set_var(key_env, sentinel);
    let temp = TempDir::new().unwrap();
    let (base_url, captured) = chat_stub();
    let config = write_config(&temp, &base_url, key_env);
    let records = temp.path().join("runs");
    let output = cli(
        &[
            "run",
            "--task",
            path("tasks/shipping-threshold/task.json").to_str().unwrap(),
            "--config",
            config.to_str().unwrap(),
            "--records-dir",
            records.to_str().unwrap(),
            "--json",
        ],
        &runner(),
    );
    assert_eq!(output.exit_code, 3, "{}", output.stderr);
    let record = RunRecord::from_json_bytes(output.stdout.as_bytes()).expect("record");
    let first = captured
        .recv_timeout(Duration::from_secs(10))
        .expect("first request");
    let second = captured
        .recv_timeout(Duration::from_secs(10))
        .expect("second request");
    let authorization = first
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("authorization"))
        .map(|(_, value)| value.as_str());
    let expected_authorization = format!("Bearer {sentinel}");
    assert_eq!(authorization, Some(expected_authorization.as_str()));
    assert_eq!(sha256_digest(&first.body), record.requests[0].input_digest);
    assert_eq!(sha256_digest(&second.body), record.requests[1].input_digest);
    let second_body: Value = serde_json::from_slice(&second.body).unwrap();
    let tool_message = second_body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == json!("tool"))
        .expect("tool message");
    assert_eq!(tool_message["content"], json!(record.tools[0].output));
    // The tool result the model actually receives is the structured envelope,
    // so status travels with the output text.
    let content: Value = serde_json::from_str(
        tool_message["content"]
            .as_str()
            .expect("the tool message content is a JSON string"),
    )
    .expect("the tool result is JSON");
    assert_eq!(content["ok"], json!(record.tools[0].ok));
    assert_eq!(content["errorCode"], Value::Null);
    assert!(content.get("truncated").is_some());
    assert_eq!(record.requests[1].feedback[0].tool_seq, record.tools[0].seq);
    let mut hits =
        output.stdout.matches(sentinel).count() + output.stderr.matches(sentinel).count();
    hits += scan_for(&records, sentinel);
    assert_eq!(hits, 0, "the credential was persisted");
    std::env::remove_var(key_env);
}
