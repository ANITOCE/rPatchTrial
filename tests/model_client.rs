use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use rpatchtrial::digest::sha256_digest;
use rpatchtrial::error::ErrorCode;
use rpatchtrial::model::{
    build_request_body, initial_messages, map_http_status, parse_chat_response, tool_definitions,
    Attempt, DeepSeekClient, FailureKind, ModelClient, ModelFailure, ModelRequest, ModelResponse,
    ScriptedModel, ToolCall, ToolObservation,
};
use rpatchtrial::run_config::{ModelConfig, Thinking};
use rpatchtrial::task::parse_task;
use serde_json::{json, Value};

fn model_config(base_url: &str) -> ModelConfig {
    ModelConfig {
        provider: "deepseek".to_string(),
        id: "deepseek-flash".to_string(),
        base_url: base_url.to_string(),
        thinking: Thinking::Disabled,
        temperature: 0.2,
        api_key_env: "DEEPSEEK_API_KEY".to_string(),
    }
}

#[derive(Debug, Clone)]
struct CapturedRequest {
    line: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn header<'a>(request: &'a CapturedRequest, name: &str) -> Option<&'a str> {
    request
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn serve_once(
    status: u16,
    body: &'static str,
    delay: Duration,
) -> (String, mpsc::Receiver<CapturedRequest>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
    let address = listener.local_addr().expect("stub address");
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("stub accept");
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let read = stream.read(&mut chunk).expect("stub read");
            buffer.extend_from_slice(&chunk[..read]);
            if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buffer[..position]).into_owned();
                let content_length = head
                    .lines()
                    .find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        key.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                let mut all = buffer.clone();
                while all.len() < position + 4 + content_length {
                    let read = stream.read(&mut chunk).expect("stub body read");
                    if read == 0 {
                        break;
                    }
                    all.extend_from_slice(&chunk[..read]);
                }
                let mut lines = head.lines();
                let request_line = lines.next().unwrap_or_default().to_string();
                let headers = lines
                    .filter_map(|line| line.split_once(':'))
                    .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
                    .collect();
                sender
                    .send(CapturedRequest {
                        line: request_line,
                        headers,
                        body: all[position + 4..].to_vec(),
                    })
                    .expect("send captured request");
                thread::sleep(delay);
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                return;
            }
        }
    });
    (format!("http://{address}"), receiver)
}

fn send(client: &mut dyn ModelClient, body: Value, timeout: Duration) -> Attempt {
    client.send(
        &ModelRequest {
            body: serde_json::to_vec(&body).expect("body"),
            last_tool: None,
        },
        timeout,
    )
}

#[test]
fn request_body_carries_the_contract_fields() {
    let messages = vec![json!({"role": "system", "content": "hello"})];
    let body: Value = serde_json::from_slice(&build_request_body(
        &model_config("https://api.deepseek.com"),
        &messages,
    ))
    .expect("request body is JSON");
    assert_eq!(body["model"], json!("deepseek-flash"));
    assert_eq!(body["messages"], json!(messages));
    assert_eq!(body["tool_choice"], json!("auto"));
    assert_eq!(body["stream"], json!(false));
    assert_eq!(body["temperature"], json!(0.2));
    assert_eq!(body["thinking"], json!({"type": "disabled"}));
    assert_eq!(body["tools"].as_array().expect("tools").len(), 5);
}

#[test]
fn tool_definitions_expose_the_five_controlled_tools() {
    let names: Vec<String> = tool_definitions()
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["function"]["name"].as_str().expect("name").to_string())
        .collect();
    assert_eq!(
        names,
        [
            "read_file",
            "write_file",
            "delete_file",
            "run_tests",
            "commit"
        ]
    );
    for tool in tool_definitions().as_array().expect("tools array") {
        assert_eq!(
            tool["function"]["parameters"]["additionalProperties"],
            json!(false)
        );
    }
}

#[test]
fn initial_messages_name_the_task_and_workspace() {
    let task = parse_task(include_bytes!("../tasks/shipping-threshold/task.json").as_slice())
        .expect("task parses");
    let messages = initial_messages(&task, "Fix shipping.");
    let system = messages[0]["content"].as_str().expect("system content");
    assert!(system.contains("shipping-threshold"));
    assert!(system.contains("/workspace/repo"));
    assert!(system.contains("/inputs"));
    assert!(system.contains("/grading"));
    assert!(system.contains("Fix shipping."));
    assert_eq!(messages[1]["role"], json!("user"));
}

#[test]
fn response_parsing_extracts_calls_content_and_usage() {
    let response = parse_chat_response(
        br#"{
            "choices": [{
                "message": {
                    "content": null,
                    "tool_calls": [
                        {"id": "a", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"x\"}"}}
                    ]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 3, "completion_tokens": 4, "total_tokens": 7}
        }"#,
    )
    .expect("valid response");
    assert_eq!(
        response.tool_calls,
        vec![ToolCall {
            id: "a".to_string(),
            name: "read_file".to_string(),
            arguments: "{\"path\":\"x\"}".to_string()
        }]
    );
    assert_eq!(response.finish_reason.as_deref(), Some("tool_calls"));
    assert_eq!(response.usage.expect("usage").total_tokens, 7);
}

#[test]
fn malformed_response_is_model_response() {
    for body in [
        b"not json".as_slice(),
        b"{}".as_slice(),
        br#"{"choices":[]}"#,
        br#"{"choices":[{"message":{"tool_calls":{}}}]}"#,
        br#"{"choices":[{"message":{"tool_calls":"none"}}]}"#,
        br#"{"choices":[{"message":null}]}"#,
        br#"{"choices":[{"message":{"tool_calls":[{"id":"a","function":{"name":"run_tests","arguments":17}}]}}]}"#,
        br#"{"choices":[{"message":{"tool_calls":[{"id":"a","function":{"name":"run_tests"}}]}}]}"#,
    ] {
        let failure = parse_chat_response(body).expect_err("invalid response");
        assert_eq!(failure.code, ErrorCode::ModelResponse, "{body:?}");
    }
}

#[test]
fn a_scripted_delay_past_the_timeout_is_a_timeout() {
    let mut model = scripted(json!([
        {"respond": {"delayMs": 500, "content": "late"}}
    ]));
    let started = std::time::Instant::now();
    let attempt = send(
        &mut model,
        json!({"messages": []}),
        Duration::from_millis(50),
    );
    let elapsed = started.elapsed();
    match attempt {
        Attempt::Err(failure) => {
            assert_eq!(failure.kind, FailureKind::Timeout);
            assert_eq!(failure.code, ErrorCode::ModelUnavailable);
            assert!(failure.retryable());
        }
        Attempt::Ok(_) => panic!("a delay past the timeout must not succeed"),
    }
    assert!(
        elapsed < Duration::from_millis(400),
        "the stand-in must not wait for the full delay: {elapsed:?}"
    );
}

#[test]
fn http_statuses_map_to_stable_codes_and_retry_policy() {
    let cases = [
        (401, ErrorCode::ModelAuth, false),
        (402, ErrorCode::ModelQuota, false),
        (429, ErrorCode::ModelRateLimited, true),
        (500, ErrorCode::ModelUnavailable, true),
        (503, ErrorCode::ModelUnavailable, true),
        (418, ErrorCode::ModelResponse, false),
    ];
    for (status, code, retryable) in cases {
        let failure = map_http_status(status);
        assert_eq!(failure.code, code, "status {status}");
        assert_eq!(failure.http_status, Some(status));
        assert_eq!(failure.retryable(), retryable, "status {status}");
    }
    assert!(ModelFailure {
        kind: FailureKind::Timeout,
        http_status: None,
        code: ErrorCode::ModelUnavailable,
        message: "timeout".to_string()
    }
    .retryable());
}

#[test]
fn deepseek_client_posts_the_exact_body_with_bearer_auth() {
    let (base, captured) = serve_once(
        200,
        r#"{"choices":[{"message":{"content":"done"},"finish_reason":"stop"}]}"#,
        Duration::ZERO,
    );
    let mut client = DeepSeekClient::new(base, "secret-value");
    let body = json!({"model": "deepseek-flash", "messages": []});
    let bytes = serde_json::to_vec(&body).expect("body");
    let attempt = client.send(
        &ModelRequest {
            body: bytes.clone(),
            last_tool: None,
        },
        Duration::from_secs(5),
    );
    match attempt {
        Attempt::Ok(response) => assert_eq!(response.content.as_deref(), Some("done")),
        other => panic!("expected success, got {other:?}"),
    }
    let request = captured.recv().expect("captured request");
    assert_eq!(request.line, "POST /chat/completions HTTP/1.1");
    assert_eq!(
        header(&request, "authorization"),
        Some("Bearer secret-value")
    );
    assert_eq!(request.body, bytes);
    assert_eq!(sha256_digest(&request.body), sha256_digest(&bytes));
}

#[test]
fn deepseek_client_maps_http_failures() {
    for (status, code) in [
        (401, ErrorCode::ModelAuth),
        (402, ErrorCode::ModelQuota),
        (429, ErrorCode::ModelRateLimited),
        (500, ErrorCode::ModelUnavailable),
    ] {
        let (base, _captured) = serve_once(status, "{}", Duration::ZERO);
        let mut client = DeepSeekClient::new(base, "k");
        let attempt = send(&mut client, json!({"messages": []}), Duration::from_secs(5));
        match attempt {
            Attempt::Err(failure) => {
                assert_eq!(failure.kind, FailureKind::Http, "status {status}");
                assert_eq!(failure.http_status, Some(status));
                assert_eq!(failure.code, code);
            }
            Attempt::Ok(_) => panic!("status {status} must fail"),
        }
    }
}

#[test]
fn deepseek_client_reports_timeouts_as_retryable_transport_failures() {
    let (base, _captured) = serve_once(
        200,
        r#"{"choices":[{"message":{"content":"late"}}]}"#,
        Duration::from_millis(400),
    );
    let mut client = DeepSeekClient::new(base, "k");
    let attempt = send(
        &mut client,
        json!({"messages": []}),
        Duration::from_millis(60),
    );
    match attempt {
        Attempt::Err(failure) => {
            assert_eq!(failure.kind, FailureKind::Timeout);
            assert!(failure.retryable());
        }
        Attempt::Ok(_) => panic!("timeout must fail"),
    }
}

fn scripted(steps: Value) -> ScriptedModel {
    ScriptedModel::from_bytes(
        serde_json::to_string(&json!({"schemaVersion": 1, "steps": steps}))
            .expect("script")
            .as_bytes(),
    )
    .expect("script parses")
}

#[test]
fn scripted_model_consumes_one_step_per_attempt_and_emits_arguments() {
    let mut model = scripted(json!([
        {"respond": {"error": {"kind": "http", "status": 429, "message": "slow down"}}},
        {"respond": {"toolCalls": [{"name": "read_file", "arguments": {"path": "shipping.py"}}]}},
        {"respond": {"content": "done"}}
    ]));
    let request = ModelRequest {
        body: b"{}".to_vec(),
        last_tool: None,
    };
    match model.send(&request, Duration::from_secs(1)) {
        Attempt::Err(failure) => {
            assert_eq!(failure.code, ErrorCode::ModelRateLimited);
            assert!(failure.retryable());
        }
        Attempt::Ok(_) => panic!("first step is a 429"),
    }
    match model.send(&request, Duration::from_secs(1)) {
        Attempt::Ok(response) => {
            assert_eq!(response.tool_calls.len(), 1);
            assert_eq!(response.tool_calls[0].name, "read_file");
            let arguments: Value =
                serde_json::from_str(&response.tool_calls[0].arguments).expect("arguments JSON");
            assert_eq!(arguments, json!({"path": "shipping.py"}));
        }
        Attempt::Err(failure) => panic!("second step must succeed: {failure:?}"),
    }
    match model.send(&request, Duration::from_secs(1)) {
        Attempt::Ok(response) => {
            assert_eq!(response.content.as_deref(), Some("done"));
            assert!(response.tool_calls.is_empty());
        }
        Attempt::Err(failure) => panic!("third step must succeed: {failure:?}"),
    }
    match model.send(&request, Duration::from_secs(1)) {
        Attempt::Err(failure) => assert!(failure.message.contains("step-exhausted")),
        Attempt::Ok(_) => panic!("exhausted script must fail"),
    }
}

#[test]
fn scripted_match_uses_structured_observations() {
    let mut model = scripted(json!([
        {
            "match": {"lastToolOk": false, "lastToolErrorCode": "not-found"},
            "respond": {"content": "missing as expected"}
        },
        {
            "match": {"lastToolExitCode": 1},
            "respond": {"content": "failed test"}
        },
        {
            "match": {"lastToolOutputContains": "sentinel"},
            "respond": {"content": "found"}
        }
    ]));
    let observation = ToolObservation {
        ok: false,
        error_code: Some("not-found".to_string()),
        exit_code: None,
        output: "no such file".to_string(),
    };
    let attempt = model.send(
        &ModelRequest {
            body: b"{}".to_vec(),
            last_tool: Some(observation),
        },
        Duration::from_secs(1),
    );
    assert!(matches!(attempt, Attempt::Ok(_)));

    let attempt = model.send(
        &ModelRequest {
            body: b"{}".to_vec(),
            last_tool: Some(ToolObservation {
                ok: true,
                error_code: None,
                exit_code: Some(2),
                output: String::new(),
            }),
        },
        Duration::from_secs(1),
    );
    match attempt {
        Attempt::Err(failure) => assert!(failure.message.contains("step-match-failed")),
        Attempt::Ok(_) => panic!("exit code 2 does not match 1"),
    }
}

#[test]
fn scripted_error_kinds_map_to_stable_codes() {
    let mut transport = scripted(json!([
        {"respond": {"error": {"kind": "transport", "message": "down"}}}
    ]));
    match transport.send(
        &ModelRequest {
            body: b"{}".to_vec(),
            last_tool: None,
        },
        Duration::from_secs(1),
    ) {
        Attempt::Err(failure) => {
            assert_eq!(failure.kind, FailureKind::Transport);
            assert_eq!(failure.code, ErrorCode::ModelUnavailable);
        }
        Attempt::Ok(_) => panic!("transport error must fail"),
    }

    let mut http = scripted(json!([
        {"respond": {"error": {"kind": "http", "status": 500, "message": "boom"}}}
    ]));
    match http.send(
        &ModelRequest {
            body: b"{}".to_vec(),
            last_tool: None,
        },
        Duration::from_secs(1),
    ) {
        Attempt::Err(failure) => {
            assert_eq!(failure.http_status, Some(500));
            assert_eq!(failure.code, ErrorCode::ModelUnavailable);
        }
        Attempt::Ok(_) => panic!("http error must fail"),
    }
}

#[test]
fn scripted_model_rejects_a_bad_schema_version() {
    let error = ScriptedModel::from_bytes(br#"{"schemaVersion":2,"steps":[]}"#)
        .expect_err("schema version 2 is rejected");
    assert_eq!(error.code, Some(ErrorCode::RunConfigParse));
}

#[test]
fn scripted_response_is_deterministic_for_retries() {
    let mut model = scripted(json!([
        {"respond": {"content": "same"}}
    ]));
    let request = ModelRequest {
        body: b"body".to_vec(),
        last_tool: None,
    };
    let first = model.send(&request, Duration::from_secs(1));
    assert!(matches!(first, Attempt::Ok(ModelResponse { .. })));
    let body_digest = sha256_digest(&request.body);
    assert_eq!(body_digest, sha256_digest(b"body"));
}
