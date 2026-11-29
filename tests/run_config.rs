use rpatchtrial::error::{ErrorCode, Stage};
use rpatchtrial::run_config::{parse_config, Thinking};
use rpatchtrial::task::Budgets;
use serde_json::{json, Value};

fn budgets() -> Budgets {
    Budgets {
        agent_wall_clock_seconds: 1800,
        max_model_requests: 40,
    }
}

fn minimal() -> Value {
    json!({
        "schemaVersion": 1,
        "model": {
            "provider": "deepseek",
            "id": "deepseek-flash",
            "baseUrl": "https://api.deepseek.com"
        },
        "developmentTests": {
            "command": ["python3", "-m", "pytest", "-q"]
        }
    })
}

fn parse(value: &Value) -> rpatchtrial::error::Result<rpatchtrial::run_config::ResolvedConfig> {
    parse_config(value.to_string().as_bytes(), &budgets())
}

fn assert_schema_error(value: &Value, needle: &str) {
    let error = parse(value).expect_err("configuration must be rejected");
    assert_eq!(error.stage, Stage::AgentInput);
    assert_eq!(error.code, Some(ErrorCode::RunConfigSchema));
    assert!(
        error.message.contains(needle),
        "message {:?} does not mention {needle:?}",
        error.message
    );
}

#[test]
fn minimal_configuration_gets_contract_defaults() {
    let config = parse(&minimal()).expect("minimal configuration is valid");
    assert_eq!(config.model.provider, "deepseek");
    assert_eq!(config.model.thinking, Thinking::Disabled);
    assert_eq!(config.model.temperature, 0.2);
    assert_eq!(config.model.api_key_env, "DEEPSEEK_API_KEY");
    assert_eq!(config.development_tests.workdir, "/workspace/repo");
    assert_eq!(config.development_tests.timeout_seconds, 120);
    assert_eq!(config.limits.wall_clock_seconds, 1800);
    assert_eq!(config.limits.max_model_requests, 40);
    assert_eq!(config.limits.max_model_retries, 2);
    assert_eq!(config.limits.request_timeout_seconds, 300);
    assert_eq!(config.limits.tool_timeout_seconds, 120);
    assert_eq!(config.limits.max_tool_output_bytes, 16384);
    assert_eq!(config.limits.max_file_read_bytes, 65536);
}

#[test]
fn unknown_fields_are_rejected() {
    let mut value = minimal();
    value["surprise"] = json!(true);
    assert_schema_error(&value, "surprise");

    let mut nested = minimal();
    nested["model"]["extra"] = json!(1);
    assert_schema_error(&nested, "extra");
}

#[test]
fn numeric_limits_must_be_positive_and_requests_at_least_one() {
    for (field, value) in [
        ("wallClockSeconds", json!(0)),
        ("maxModelRequests", json!(0)),
        ("requestTimeoutSeconds", json!(0)),
        ("toolTimeoutSeconds", json!(0)),
        ("maxToolOutputBytes", json!(0)),
        ("maxFileReadBytes", json!(0)),
    ] {
        let mut config = minimal();
        config["limits"] = json!({ field: value });
        assert_schema_error(&config, field);
    }

    let mut zero_retries = minimal();
    zero_retries["limits"] = json!({ "maxModelRetries": 0 });
    let config = parse(&zero_retries).expect("zero retries is allowed");
    assert_eq!(config.limits.max_model_retries, 0);
}

#[test]
fn base_url_rejects_non_http_and_userinfo() {
    for url in [
        "ftp://api.deepseek.com",
        "https://user:secret@api.deepseek.com",
        "https://user@api.deepseek.com",
        "api.deepseek.com",
    ] {
        let mut config = minimal();
        config["model"]["baseUrl"] = json!(url);
        assert_schema_error(&config, "baseUrl");
    }
}

#[test]
fn workdir_must_stay_below_workspace() {
    for workdir in [
        "/tmp",
        "/workspace2",
        "workspace/repo",
        "/",
        "/workspace/../etc",
        "/workspace/repo/../..",
        "/workspace/repo/../../etc",
        "/workspace/../workspace/repo",
        "/workspace/rep o",
        "/workspace/repo\\sub",
    ] {
        let mut config = minimal();
        config["developmentTests"]["workdir"] = json!(workdir);
        assert_schema_error(&config, "workdir");
    }

    // The approved schema pattern `^/workspace(/[^\s]*)?$` accepts the root,
    // a trailing separator, repeated separators, `.` segments and `..` segments
    // that stay inside the workspace, and so must the parser.
    for workdir in [
        "/workspace",
        "/workspace/",
        "/workspace/repo/",
        "/workspace//repo",
        "/workspace/./repo",
        "/workspace/repo/../repo",
    ] {
        let mut config = minimal();
        config["developmentTests"]["workdir"] = json!(workdir);
        assert_eq!(
            parse(&config)
                .expect("a path below the workspace is valid")
                .development_tests
                .workdir,
            workdir
        );
    }

    let mut config = minimal();
    config["developmentTests"]["workdir"] = json!("/workspace/repo/sub");
    assert_eq!(
        parse(&config)
            .expect("nested workspace is valid")
            .development_tests
            .workdir,
        "/workspace/repo/sub"
    );
}

#[test]
fn api_key_env_must_be_a_variable_name() {
    for name in ["", "1KEY", "A-B", "A B"] {
        let mut config = minimal();
        config["model"]["apiKeyEnv"] = json!(name);
        assert_schema_error(&config, "apiKeyEnv");
    }
}

#[test]
fn thinking_must_stay_disabled() {
    let mut config = minimal();
    config["model"]["thinking"] = json!("enabled");
    assert_schema_error(&config, "thinking");
}

#[test]
fn limits_are_the_smaller_of_configuration_and_task_budget() {
    let mut smaller = minimal();
    smaller["limits"] = json!({ "wallClockSeconds": 900, "maxModelRequests": 10 });
    let config = parse(&smaller).expect("valid limits");
    assert_eq!(config.limits.wall_clock_seconds, 900);
    assert_eq!(config.limits.max_model_requests, 10);

    let mut larger = minimal();
    larger["limits"] = json!({ "wallClockSeconds": 3600, "maxModelRequests": 100 });
    let config = parse(&larger).expect("valid limits");
    assert_eq!(config.limits.wall_clock_seconds, 1800);
    assert_eq!(config.limits.max_model_requests, 40);
}

#[test]
fn malformed_json_is_a_parse_error() {
    let error = parse_config(b"{ not json", &budgets()).expect_err("malformed JSON is rejected");
    assert_eq!(error.stage, Stage::AgentInput);
    assert_eq!(error.code, Some(ErrorCode::RunConfigParse));
}

#[test]
fn missing_required_sections_are_schema_errors() {
    let mut no_model = minimal();
    no_model.as_object_mut().unwrap().remove("model");
    assert_schema_error(&no_model, "model");

    let mut no_command = minimal();
    no_command["developmentTests"] = json!({});
    assert_schema_error(&no_command, "command");

    let mut empty_command = minimal();
    empty_command["developmentTests"]["command"] = json!([]);
    assert_schema_error(&empty_command, "command");
}

#[test]
fn explicit_values_are_kept() {
    let mut value = minimal();
    value["model"]["temperature"] = json!(1.5);
    value["model"]["apiKeyEnv"] = json!("RPT_KEY");
    value["developmentTests"]["timeoutSeconds"] = json!(9);
    let config = parse(&value).expect("explicit values are valid");
    assert_eq!(config.model.temperature, 1.5);
    assert_eq!(config.model.api_key_env, "RPT_KEY");
    assert_eq!(config.development_tests.timeout_seconds, 9);
}
