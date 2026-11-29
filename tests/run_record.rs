use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rpatchtrial::digest::{sha256_digest, DIGEST_PREFIX};
use rpatchtrial::error::{ErrorCode, Stage};
use rpatchtrial::ids;
use rpatchtrial::record::TaskSnapshot;
use rpatchtrial::run_config::parse_config;
use rpatchtrial::run_record::{
    rules, Artifacts, CandidateRecord, CleanupFacts, CommitRecord, EndReason, EnvironmentRecord,
    Exhausted, FeedbackItem, GradingBinding, GradingOutcome, RegradableReason, RequestRecord,
    RequestStatus, RequestToolCall, RunCheck, RunError, RunRecord, RunTaskSource, RunTiming,
    Submission, ToolErrorCode, ToolInterrupt, ToolRecord, Usage,
};
use rpatchtrial::task::{parse_task, Budgets};
use serde_json::{json, Value};
use tempfile::TempDir;

const TASK_BYTES: &[u8] = include_bytes!("../tasks/shipping-threshold/task.json");
const PRE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const POST: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const POST_2: &str = "cccccccccccccccccccccccccccccccccccccccc";
const CREATED: &str = "2026-11-27T02:00:00Z";

fn config() -> rpatchtrial::run_config::ResolvedConfig {
    parse_config(
        json!({
            "schemaVersion": 1,
            "model": {"provider": "deepseek", "id": "deepseek-flash", "baseUrl": "https://api.deepseek.com"},
            "limits": {"wallClockSeconds": 60, "maxModelRequests": 10},
            "developmentTests": {"command": ["python3", "-m", "pytest", "-q"]}
        })
        .to_string()
        .as_bytes(),
        &Budgets {
            agent_wall_clock_seconds: 60,
            max_model_requests: 10,
        },
    )
    .expect("config parses")
}

fn feedback_digest(tools: &[ToolRecord], feedback: &[FeedbackItem]) -> String {
    let lines: Vec<String> = feedback
        .iter()
        .map(|item| {
            let tool = tools
                .iter()
                .find(|tool| tool.seq == item.tool_seq)
                .expect("feedback points at a tool");
            let call_id = serde_json::to_string(&tool.call_id).expect("json string");
            let content = serde_json::to_string(&tool.output).expect("json string");
            format!("{{\"role\":\"tool\",\"tool_call_id\":{call_id},\"content\":{content}}}")
        })
        .collect();
    sha256_digest(lines.join("\n").as_bytes())
}

fn read_tool(seq: u64, turn: u64, request_index: u64) -> ToolRecord {
    ToolRecord {
        seq,
        turn,
        request_index,
        call_id: format!("call-{seq}"),
        name: "read_file".to_string(),
        input: json!({"path": "shipping.py"}),
        ok: true,
        commit_sha: None,
        error_code: None,
        output: format!("output-{seq}"),
        output_sha256: sha256_digest(format!("output-{seq}").as_bytes()),
        output_truncated: false,
        interrupted: None,
        started_at: CREATED.to_string(),
        duration_ms: 1,
    }
}

fn commit_tool(seq: u64, turn: u64, request_index: u64, sha: &str) -> ToolRecord {
    ToolRecord {
        seq,
        turn,
        request_index,
        call_id: format!("call-{seq}"),
        name: "commit".to_string(),
        input: json!({"message": "fix", "paths": ["shipping.py"]}),
        ok: true,
        commit_sha: Some(sha.to_string()),
        error_code: None,
        output: format!("committed {sha}"),
        output_sha256: sha256_digest(format!("committed {sha}").as_bytes()),
        output_truncated: false,
        interrupted: None,
        started_at: CREATED.to_string(),
        duration_ms: 1,
    }
}

fn request(index: u64, turn: u64, tools: &[ToolRecord]) -> RequestRecord {
    let feedback: Vec<FeedbackItem> = tools
        .iter()
        .filter(|tool| tool.turn < turn)
        .map(|tool| FeedbackItem {
            tool_seq: tool.seq,
            call_id: tool.call_id.clone(),
            output_sha256: tool.output_sha256.clone(),
        })
        .collect();
    let feedback_digest = feedback_digest(tools, &feedback);
    RequestRecord {
        index,
        turn,
        started_at: CREATED.to_string(),
        duration_ms: 1,
        status: RequestStatus::Ok,
        http_status: Some(200),
        budget_clamped: false,
        input_digest: sha256_digest(format!("request-{index}").as_bytes()),
        feedback_digest,
        feedback,
        finish_reason: Some("tool_calls".to_string()),
        tool_calls: vec![RequestToolCall {
            id: format!("call-{index}"),
            name: "read_file".to_string(),
            arguments: "{}".to_string(),
        }],
        usage: None,
        error: None,
    }
}

fn valid_submitted() -> RunRecord {
    let task = parse_task(TASK_BYTES).expect("task parses");
    let mut record = RunRecord::new(
        "20261127T020000Z-shipping-threshold-abcdef",
        CREATED,
        config(),
    );
    record.task_source = Some(RunTaskSource {
        file: "/tmp/shipping/task.json".to_string(),
        base_dir: "/tmp/shipping".to_string(),
        digest: sha256_digest(TASK_BYTES),
    });
    record.task = Some(TaskSnapshot::from_task(&task));
    record.usage = Usage {
        requests_used: 3,
        wall_clock_ms: 30,
        exhausted: None,
    };
    record.end_reason = EndReason::Submitted;
    record.submission = Submission {
        commit: Some(POST.to_string()),
        commits: vec![CommitRecord {
            tool_seq: 2,
            sha: POST.to_string(),
        }],
        absent_reason: None,
    };
    let patch = b"patch bytes";
    record.candidate = Some(CandidateRecord {
        commit: POST.to_string(),
        path: "candidate.patch".to_string(),
        sha256: sha256_digest(patch),
        bytes: patch.len() as u64,
    });
    let tools = vec![
        read_tool(1, 1, 1),
        commit_tool(2, 2, 2, POST),
        read_tool(3, 3, 3),
    ];
    record.requests = vec![
        request(1, 1, &tools),
        request(2, 2, &tools),
        request(3, 3, &tools),
    ];
    record.tools = tools;
    record.environment = EnvironmentRecord {
        host_os: "windows".to_string(),
        docker_context: Some("desktop-linux".to_string()),
        docker_server_version: Some("29.1.2".to_string()),
        image_id: Some(format!("sha256:{}", "1".repeat(64))),
        image_platform: Some("linux/amd64".to_string()),
        container_id: Some("container".to_string()),
        baseline_sha: Some(task.baseline.commit.clone()),
    };
    record.grading = Some(GradingBinding {
        record_id: Some("20261127T020001Z-shipping-threshold-bbbbbb".to_string()),
        record_dir: Some("runs/20261127T020001Z-shipping-threshold-bbbbbb".to_string()),
        attempted: true,
        outcome: GradingOutcome::Passed,
        stage: None,
        regradable: true,
        regradable_reason: None,
        checks: vec![RunCheck {
            id: "goal-5000".to_string(),
            executed: true,
            status: Some(rpatchtrial::record::CheckStatus::Pass),
        }],
    });
    record.cleanup = CleanupFacts {
        attempted: true,
        container_removed: Some(true),
        verified: true,
        message: None,
    };
    record.timing = RunTiming {
        started_at: CREATED.to_string(),
        finished_at: "2026-11-27T02:00:30Z".to_string(),
        duration_ms: 30_000,
    };
    record.artifacts = Artifacts {
        dir: "runs/20261127T020000Z-shipping-threshold-abcdef".to_string(),
        task: Some("task.json".to_string()),
        task_anchored: Some("task.anchored.json".to_string()),
        config: "config.json".to_string(),
        candidate: Some("candidate.patch".to_string()),
        grading_record_dir: Some("runs/20261127T020001Z-shipping-threshold-bbbbbb".to_string()),
    };
    record
}

fn violation(record: &RunRecord) -> &'static str {
    record.validate().expect_err("record must be rejected").rule
}

#[test]
fn a_complete_submitted_record_passes() {
    let record = valid_submitted();
    record.validate().expect("valid record");
    assert_eq!(record.exit_code(), 0);
    let json = record.to_json_pretty().expect("json");
    let parsed = RunRecord::from_json_bytes(json.as_bytes()).expect("roundtrip");
    assert_eq!(parsed, record);
}

#[test]
fn identity_and_timestamps_are_checked() {
    let mut record = valid_submitted();
    record.schema_version = 2;
    assert_eq!(violation(&record), rules::SCHEMA_VERSION);

    let mut record = valid_submitted();
    record.run_id = "not-a-run-id".to_string();
    assert_eq!(violation(&record), rules::RUN_ID);

    let mut record = valid_submitted();
    record.created_at = "yesterday".to_string();
    assert_eq!(violation(&record), rules::TIMESTAMP);
}

#[test]
fn request_counts_indexes_and_turn_shapes_are_checked() {
    let mut record = valid_submitted();
    record.usage.requests_used = 2;
    assert_eq!(violation(&record), rules::REQUESTS);

    let mut record = valid_submitted();
    record.requests[1].index = 5;
    assert_eq!(violation(&record), rules::REQUEST_SHAPE);

    let mut record = valid_submitted();
    record.requests[2].turn = 5;
    assert_eq!(violation(&record), rules::REQUEST_SHAPE);
}

#[test]
fn retry_attempts_share_body_digest_and_feedback() {
    let mut record = valid_submitted();
    // Turn the second request into a retry of the first and renumber the
    // remaining pieces so only the retry rule can fail.
    record.requests[1].turn = 1;
    record.requests[1].feedback.clear();
    record.requests[1].feedback_digest = sha256_digest(b"");
    record.requests[2].turn = 2;
    for (index, request) in record.requests.iter_mut().enumerate() {
        request.index = index as u64 + 1;
    }
    record.tools[1].request_index = 3;
    record.tools[2].request_index = 3;
    record.tools[2].turn = 2;
    let tools = record.tools.clone();
    record.requests[2] = request(3, 2, &tools);
    record.requests[1].input_digest = sha256_digest(b"different");
    assert_eq!(violation(&record), rules::RETRY_SHAPE);
}

#[test]
fn feedback_must_be_the_cumulative_history_for_its_turn() {
    let mut record = valid_submitted();
    record.requests[1].feedback.clear();
    record.requests[1].feedback_digest = sha256_digest(b"");
    assert_eq!(violation(&record), rules::FEEDBACK_BINDING);

    let mut record = valid_submitted();
    record.requests[2].feedback[0].output_sha256 = sha256_digest(b"changed");
    assert_eq!(violation(&record), rules::FEEDBACK_BINDING);

    let mut record = valid_submitted();
    record.requests[2].feedback_digest = sha256_digest(b"stale");
    assert_eq!(violation(&record), rules::FEEDBACK_DIGEST);
}

#[test]
fn tool_output_digests_are_recomputed() {
    let mut record = valid_submitted();
    record.tools[0].output = "tampered".to_string();
    assert_eq!(violation(&record), rules::TOOL_DIGEST);
}

#[test]
fn tool_turns_must_match_their_requests() {
    let mut record = valid_submitted();
    record.tools[0].turn = 3;
    assert_eq!(violation(&record), rules::TOOL_TURN);

    let mut record = valid_submitted();
    record.tools[0].request_index = 9;
    assert_eq!(violation(&record), rules::TOOL_TURN);
}

#[test]
fn candidate_and_commit_endpoints_must_agree() {
    let mut record = valid_submitted();
    record.candidate = None;
    assert_eq!(violation(&record), rules::CANDIDATE);

    let mut record = valid_submitted();
    record.candidate.as_mut().unwrap().commit = PRE.to_string();
    assert_eq!(violation(&record), rules::CANDIDATE);

    let mut record = valid_submitted();
    record.submission.commits[0].sha = PRE.to_string();
    assert_eq!(violation(&record), rules::COMMIT_PAIRING);

    let mut record = valid_submitted();
    record.submission.absent_reason = Some(rpatchtrial::run_record::AbsentReason::NoCommit);
    assert_eq!(violation(&record), rules::CANDIDATE);
}

#[test]
fn commits_pair_with_successful_commit_tools_in_order() {
    let mut record = valid_submitted();
    record.submission.commits = vec![CommitRecord {
        tool_seq: 1,
        sha: POST.to_string(),
    }];
    assert_eq!(violation(&record), rules::COMMIT_PAIRING);

    let mut record = valid_submitted();
    record.submission.commits = vec![
        CommitRecord {
            tool_seq: 2,
            sha: POST.to_string(),
        },
        CommitRecord {
            tool_seq: 2,
            sha: POST.to_string(),
        },
    ];
    assert_eq!(violation(&record), rules::COMMIT_PAIRING);
}

#[test]
fn baseline_commit_cannot_be_a_submission() {
    let mut record = valid_submitted();
    let baseline = record.environment.baseline_sha.clone().unwrap();
    record.submission.commits[0].sha = baseline.clone();
    record.submission.commit = Some(baseline.clone());
    record.candidate.as_mut().unwrap().commit = baseline;
    record.tools[1].commit_sha = record.submission.commit.clone();
    assert_eq!(violation(&record), rules::COMMIT_PAIRING);
}

#[test]
fn grading_requires_a_candidate() {
    let mut record = valid_submitted();
    record.candidate = None;
    record.submission.absent_reason = Some(rpatchtrial::run_record::AbsentReason::NoCommit);
    record.submission.commit = None;
    record.submission.commits.clear();
    record.tools[1].ok = false;
    record.tools[1].commit_sha = None;
    assert_eq!(violation(&record), rules::GRADING_CANDIDATE);
}

fn ended_without_candidate() -> RunRecord {
    let mut record = valid_submitted();
    record.end_reason = EndReason::EndedWithoutCandidate;
    record.submission = Submission::none(rpatchtrial::run_record::AbsentReason::NoCommit);
    record.candidate = None;
    record.grading = None;
    record.tools = vec![read_tool(1, 1, 1)];
    record.requests = vec![request(1, 1, &record.tools)];
    record.usage.requests_used = 1;
    record.artifacts.candidate = None;
    record.artifacts.grading_record_dir = None;
    record
}

#[test]
fn the_end_matrix_accepts_and_rejects_the_contract_combinations() {
    let record = ended_without_candidate();
    record.validate().expect("no-candidate end is valid");
    assert_eq!(record.exit_code(), 3);

    let mut bad = ended_without_candidate();
    bad.tools.push(commit_tool(2, 2, 2, POST));
    bad.requests.push(request(2, 2, &bad.tools));
    bad.usage.requests_used = 2;
    bad.submission = Submission {
        commit: Some(POST.to_string()),
        commits: vec![CommitRecord {
            tool_seq: 2,
            sha: POST.to_string(),
        }],
        absent_reason: None,
    };
    bad.candidate = Some(CandidateRecord {
        commit: POST.to_string(),
        path: "candidate.patch".to_string(),
        sha256: sha256_digest(b"x"),
        bytes: 1,
    });
    assert_eq!(violation(&bad), rules::END_MATRIX);

    let mut budget = ended_without_candidate();
    budget.end_reason = EndReason::BudgetExhausted;
    budget.usage.exhausted = Some(Exhausted::Requests);
    budget
        .validate()
        .expect("budget with no candidate is valid");
    assert_eq!(budget.exit_code(), 3);

    let mut missing_exhausted = ended_without_candidate();
    missing_exhausted.end_reason = EndReason::BudgetExhausted;
    assert_eq!(violation(&missing_exhausted), rules::EXHAUSTED);

    let mut failed = valid_submitted();
    failed.grading.as_mut().unwrap().outcome = GradingOutcome::Failed;
    failed.grading.as_mut().unwrap().stage = Some(Stage::PatchScope);
    failed.validate().expect("patch-scope failure is accepted");
    assert_eq!(failed.exit_code(), 1);
}

#[test]
fn input_failure_allows_an_honest_empty_record() {
    let mut record = ended_without_candidate();
    record.end_reason = EndReason::InputFailure;
    record.submission = Submission::none(rpatchtrial::run_record::AbsentReason::NoCommit);
    record.requests.clear();
    record.tools.clear();
    record.usage = Usage {
        requests_used: 0,
        wall_clock_ms: 0,
        exhausted: None,
    };
    record.error = Some(RunError {
        stage: Stage::TaskInput,
        code: Some(ErrorCode::TaskUnreadable),
        message: "missing".to_string(),
    });
    record.environment = EnvironmentRecord::host_only();
    record.cleanup = CleanupFacts::not_attempted();
    record
        .warnings
        .push("container was never started".to_string());
    record.validate().expect("input failure is valid");
    assert_eq!(record.exit_code(), 2);

    let mut lock = record.clone();
    lock.error = Some(RunError {
        stage: Stage::Internal,
        code: Some(ErrorCode::RecordLockConflict),
        message: "locked".to_string(),
    });
    lock.validate().expect("lock conflict is valid");

    let mut wrong = record;
    wrong.error = Some(RunError {
        stage: Stage::Internal,
        code: Some(ErrorCode::Internal),
        message: "wrong".to_string(),
    });
    assert_eq!(violation(&wrong), rules::ERROR_REASON);
}

#[test]
fn started_containers_must_record_cleanup() {
    let mut record = valid_submitted();
    record.cleanup = CleanupFacts {
        attempted: false,
        container_removed: None,
        verified: false,
        message: None,
    };
    assert_eq!(violation(&record), rules::CLEANUP);

    let mut record = valid_submitted();
    record.cleanup.container_removed = Some(false);
    record.cleanup.verified = false;
    assert_eq!(violation(&record), rules::CLEANUP);

    let mut record = valid_submitted();
    record.cleanup.container_removed = None;
    record.cleanup.verified = true;
    assert_eq!(violation(&record), rules::CLEANUP);

    let mut record = valid_submitted();
    record.cleanup.container_removed = Some(false);
    record.cleanup.verified = false;
    record.warnings.push("cleanup not verified".to_string());
    record
        .validate()
        .expect("unverified cleanup is allowed with a warning");
}

#[test]
fn regradable_facts_are_bidirectional() {
    let mut record = valid_submitted();
    record.grading.as_mut().unwrap().regradable_reason = Some(RegradableReason::CandidateMissing);
    assert_eq!(violation(&record), rules::REGRADABLE);

    let mut record = valid_submitted();
    record.grading.as_mut().unwrap().regradable = false;
    assert_eq!(violation(&record), rules::REGRADABLE);

    let mut record = valid_submitted();
    record.grading.as_mut().unwrap().record_id = None;
    record.grading.as_mut().unwrap().regradable = false;
    record.grading.as_mut().unwrap().regradable_reason = Some(RegradableReason::RecordMissing);
    record
        .validate()
        .expect("a missing record is not regradable");
}

#[test]
fn grading_stage_matches_outcome() {
    let mut record = valid_submitted();
    record.grading.as_mut().unwrap().outcome = GradingOutcome::Passed;
    record.grading.as_mut().unwrap().stage = Some(Stage::PatchApply);
    assert_eq!(violation(&record), rules::GRADING_STAGE);

    let mut record = valid_submitted();
    record.grading.as_mut().unwrap().outcome = GradingOutcome::Error;
    record.grading.as_mut().unwrap().stage = None;
    assert_eq!(violation(&record), rules::GRADING_STAGE);

    let mut record = valid_submitted();
    record.grading.as_mut().unwrap().outcome = GradingOutcome::Error;
    record.grading.as_mut().unwrap().stage = Some(Stage::PatchApply);
    assert_eq!(violation(&record), rules::GRADING_STAGE);
}

#[test]
fn top_level_error_stage_follows_the_end_reason() {
    let mut record = valid_submitted();
    record.end_reason = EndReason::ModelServiceError;
    record.error = Some(RunError {
        stage: Stage::Environment,
        code: Some(ErrorCode::DockerUnavailable),
        message: "wrong stage".to_string(),
    });
    assert_eq!(violation(&record), rules::ERROR_REASON);

    let mut record = valid_submitted();
    record.end_reason = EndReason::ToolEnvironmentFailure;
    record.error = Some(RunError {
        stage: Stage::Environment,
        code: Some(ErrorCode::ReadinessTimeout),
        message: "not ready".to_string(),
    });
    record.cleanup.container_removed = Some(true);
    record.cleanup.verified = true;
    record
        .validate()
        .expect("started container environment failure is valid");
}

#[test]
fn baseline_sha_must_equal_the_task_baseline() {
    let mut record = valid_submitted();
    record.environment.baseline_sha = Some(PRE.to_string());
    assert_eq!(violation(&record), rules::BASELINE);
}

#[test]
fn commit_unconfirmed_is_tied_to_the_terminal_commit_tool() {
    let mut record = valid_submitted();
    record.end_reason = EndReason::InternalError;
    record.error = Some(RunError {
        stage: Stage::Internal,
        code: Some(ErrorCode::CommitUnconfirmed),
        message: "commit-unconfirmed".to_string(),
    });
    record.submission = Submission::none(rpatchtrial::run_record::AbsentReason::CommitUnconfirmed);
    record.candidate = None;
    record.grading = None;
    record.artifacts.candidate = None;
    record.artifacts.grading_record_dir = None;
    let mut tool = commit_tool(2, 2, 2, POST);
    tool.ok = false;
    tool.commit_sha = None;
    tool.error_code = Some(ToolErrorCode::CommitUnconfirmed);
    tool.interrupted = None;
    record.tools = vec![read_tool(1, 1, 1), tool];
    record.requests = vec![request(1, 1, &record.tools), request(2, 2, &record.tools)];
    record.usage.requests_used = 2;
    record.warnings.push("HEAD may have advanced".to_string());
    record
        .validate()
        .expect("commit-unconfirmed shape is valid");

    let mut on_read = record.clone();
    on_read.tools[0].error_code = Some(ToolErrorCode::CommitUnconfirmed);
    assert_eq!(violation(&on_read), rules::COMMIT_UNCONFIRMED);

    let mut interrupted = record.clone();
    interrupted.tools[1].interrupted = Some(ToolInterrupt::BudgetTimeout);
    assert_eq!(violation(&interrupted), rules::COMMIT_UNCONFIRMED);

    let mut with_request = record;
    with_request
        .requests
        .push(request(3, 3, &with_request.tools));
    with_request.usage.requests_used = 3;
    assert_eq!(violation(&with_request), rules::INTERRUPT);
}

#[test]
fn commit_unconfirmed_requires_its_own_error_code() {
    let mut record = valid_submitted();
    record.end_reason = EndReason::InternalError;
    record.error = Some(RunError {
        stage: Stage::Internal,
        code: Some(ErrorCode::Internal),
        message: "commit-unconfirmed".to_string(),
    });
    record.submission = Submission::none(rpatchtrial::run_record::AbsentReason::CommitUnconfirmed);
    record.candidate = None;
    record.grading = None;
    record.artifacts.candidate = None;
    record.artifacts.grading_record_dir = None;
    let mut tool = commit_tool(2, 2, 2, POST);
    tool.ok = false;
    tool.commit_sha = None;
    tool.error_code = Some(ToolErrorCode::CommitUnconfirmed);
    tool.interrupted = None;
    record.tools = vec![read_tool(1, 1, 1), tool];
    record.requests = vec![request(1, 1, &record.tools), request(2, 2, &record.tools)];
    record.usage.requests_used = 2;
    record.warnings.push("HEAD may have advanced".to_string());
    assert_eq!(violation(&record), rules::COMMIT_UNCONFIRMED);
}

#[test]
fn a_top_level_commit_unconfirmed_code_requires_the_matching_shape() {
    // data-model §2.6 6b: the code and the shape are bound in both directions,
    // so a stray code cannot describe a run that never lost HEAD. The record
    // below has no successful commit tool at all, only the top-level code.
    let mut record = valid_submitted();
    record.end_reason = EndReason::InternalError;
    record.error = Some(RunError {
        stage: Stage::Internal,
        code: Some(ErrorCode::CommitUnconfirmed),
        message: "commit-unconfirmed".to_string(),
    });
    record.tools = vec![read_tool(1, 1, 1), read_tool(2, 2, 2)];
    record.requests = vec![request(1, 1, &record.tools), request(2, 2, &record.tools)];
    record.usage.requests_used = 2;
    record.submission = Submission::none(rpatchtrial::run_record::AbsentReason::NoCommit);
    record.candidate = None;
    record.grading = None;
    record.artifacts.candidate = None;
    record.artifacts.grading_record_dir = None;
    record.warnings.push("no candidate".to_string());
    assert_eq!(violation(&record), rules::COMMIT_UNCONFIRMED);
}

#[test]
fn an_unconfirmed_commit_may_keep_earlier_confirmed_commits() {
    let mut record = valid_submitted();
    let first = commit_tool(2, 2, 2, POST);
    let mut second = commit_tool(3, 3, 3, POST_2);
    second.ok = false;
    second.commit_sha = None;
    second.error_code = Some(ToolErrorCode::CommitUnconfirmed);
    second.interrupted = None;
    record.tools = vec![read_tool(1, 1, 1), first, second];
    record.requests = vec![
        request(1, 1, &record.tools),
        request(2, 2, &record.tools),
        request(3, 3, &record.tools),
    ];
    record.usage.requests_used = 3;
    record.submission.commits = vec![rpatchtrial::run_record::CommitRecord {
        tool_seq: 2,
        sha: POST.to_string(),
    }];
    record.submission.commit = None;
    record.submission.absent_reason =
        Some(rpatchtrial::run_record::AbsentReason::CommitUnconfirmed);
    record.end_reason = EndReason::InternalError;
    record.error = Some(RunError {
        stage: Stage::Internal,
        code: Some(ErrorCode::CommitUnconfirmed),
        message: "commit-unconfirmed".to_string(),
    });
    record.candidate = None;
    record.grading = None;
    record.artifacts.candidate = None;
    record.artifacts.grading_record_dir = None;
    record.warnings.push("HEAD may have advanced".to_string());
    record
        .validate()
        .expect("a confirmed history survives an unconfirmed commit");
}

#[test]
fn an_interrupted_tool_is_terminal() {
    let mut record = valid_submitted();
    record.tools[2].interrupted = Some(ToolInterrupt::BudgetTimeout);
    record.usage.exhausted = Some(Exhausted::WallClock);
    record.end_reason = EndReason::BudgetExhausted;
    record.requests.push(request(4, 4, &record.tools));
    record.usage.requests_used = 4;
    assert_eq!(violation(&record), rules::INTERRUPT);

    let mut record = valid_submitted();
    record.tools[2].interrupted = Some(ToolInterrupt::StopUnconfirmed);
    record.end_reason = EndReason::ToolEnvironmentFailure;
    record.error = Some(RunError {
        stage: Stage::ToolEnvironment,
        code: Some(ErrorCode::ToolEnvironment),
        message: "unknown".to_string(),
    });
    record
        .validate()
        .expect("terminal stop-unconfirmed is valid");
}

#[test]
fn secret_values_are_not_part_of_the_record() {
    let name = "RPT_RECORD_TEST_SECRET";
    std::env::set_var(name, "secret-token-42");
    let mut record = valid_submitted();
    record.config.model.api_key_env = name.to_string();
    record.warnings.push("Bearer secret-token-42".to_string());
    assert_eq!(violation(&record), rules::SECRET);
    std::env::remove_var(name);
}

fn write_task_fixture(root: &Path) -> (Vec<u8>, PathBuf) {
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    let status = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(&repo)
        .status()
        .expect("git init");
    assert!(status.success());
    fs::create_dir_all(root.join("materials")).unwrap();
    fs::write(root.join("materials/run_checks.py"), "print('ok')\n").unwrap();
    fs::write(root.join("problem.md"), "Fix shipping.\n").unwrap();
    let value = json!({
        "schemaVersion": 1,
        "taskId": "shipping-threshold",
        "taskVersion": "1.0.0",
        "problemStatement": "problem.md",
        "baseline": {"repository": "repo", "commit": "c1ee7f8237998c7008d629ca991e26b7b22b71b5"},
        "image": {"reference": "rust:1.91.1", "digest": format!("sha256:{}", "8".repeat(64)), "platform": "linux/amd64"},
        "grading": {
            "materialsDir": "materials",
            "testsDigest": format!("sha256:{}", "9".repeat(64)),
            "entrypoint": ["python3", "/grading/run_checks.py", "{results}"],
            "resultsPath": "/workspace/results.jsonl",
            "workspace": "/workspace",
            "worktree": "/workspace/repo"
        },
        "expectedChecks": [{"id": "goal-5000", "kind": "goal", "description": "goal"}],
        "allowedPaths": ["shipping.py"],
        "timeouts": {"gradingSeconds": 120},
        "budgets": {"agentWallClockSeconds": 60, "maxModelRequests": 10}
    });
    let bytes = serde_json::to_vec_pretty(&value).unwrap();
    fs::write(root.join("task.json"), &bytes).unwrap();
    (bytes, root.join("task.json"))
}

fn anchor_task(root: &Path, task_value: &Value) -> Value {
    let mut anchored = task_value.clone();
    anchored["problemStatement"] = json!(root.join("problem.md").to_string_lossy());
    anchored["baseline"]["repository"] = json!(root.join("repo").to_string_lossy());
    anchored["grading"]["materialsDir"] = json!(root.join("materials").to_string_lossy());
    anchored
}

#[test]
fn verify_dir_checks_digests_anchors_and_candidate_bytes() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let (task_bytes, task_file) = write_task_fixture(root);
    let task_value: Value = serde_json::from_slice(&task_bytes).unwrap();
    let task = parse_task(&task_bytes).unwrap();
    let anchored = anchor_task(root, &task_value);
    let anchored_bytes = serde_json::to_vec_pretty(&anchored).unwrap();
    fs::write(root.join("task.anchored.json"), &anchored_bytes).unwrap();
    let patch = b"patch bytes";
    fs::write(root.join("candidate.patch"), patch).unwrap();

    let dir = root.join("20261127T020000Z-shipping-threshold-abcdef");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("task.json"), &task_bytes).unwrap();
    fs::write(dir.join("task.anchored.json"), &anchored_bytes).unwrap();
    fs::write(dir.join("candidate.patch"), patch).unwrap();

    let mut record = valid_submitted();
    record.run_id = dir.file_name().unwrap().to_string_lossy().into_owned();
    record.task_source = Some(RunTaskSource {
        file: task_file.to_string_lossy().into_owned(),
        base_dir: root.to_string_lossy().into_owned(),
        digest: sha256_digest(&task_bytes),
    });
    record.task = Some(TaskSnapshot::from_task(&task));
    record.candidate = Some(CandidateRecord {
        commit: POST.to_string(),
        path: "candidate.patch".to_string(),
        sha256: sha256_digest(patch),
        bytes: patch.len() as u64,
    });
    record.environment.baseline_sha = Some(task.baseline.commit.clone());
    record.artifacts.dir = dir.to_string_lossy().into_owned();
    record.artifacts.candidate = Some("candidate.patch".to_string());
    record.artifacts.grading_record_dir = None;
    record.grading = None;
    record.end_reason = EndReason::BudgetExhausted;
    record.usage.exhausted = Some(Exhausted::WallClock);
    fs::write(
        dir.join("config.json"),
        serde_json::to_vec_pretty(&record.config).unwrap(),
    )
    .unwrap();
    record
        .verify_dir(&dir)
        .expect("valid anchored run directory");

    let mut altered = anchored.clone();
    altered["grading"]["entrypoint"][1] = json!("/grading/Run_Checks.py");
    fs::write(
        dir.join("task.anchored.json"),
        serde_json::to_vec_pretty(&altered).unwrap(),
    )
    .unwrap();
    let error = record
        .verify_dir(&dir)
        .expect_err("case change is rejected");
    assert_eq!(error.rule, rules::ANCHORED_TASK);

    let mut altered = anchored.clone();
    altered["grading"]["entrypoint"][1] = json!("/grading/run\u{00ad}_checks.py");
    fs::write(
        dir.join("task.anchored.json"),
        serde_json::to_vec_pretty(&altered).unwrap(),
    )
    .unwrap();
    assert_eq!(
        record.verify_dir(&dir).unwrap_err().rule,
        rules::ANCHORED_TASK
    );

    fs::write(
        dir.join("task.anchored.json"),
        serde_json::to_vec_pretty(&anchored).unwrap(),
    )
    .unwrap();
    fs::write(dir.join("candidate.patch"), b"changed").unwrap();
    let error = record
        .verify_dir(&dir)
        .expect_err("candidate mismatch is rejected");
    assert_eq!(error.rule, rules::CANDIDATE);

    fs::write(dir.join("candidate.patch"), patch).unwrap();
    fs::write(dir.join("task.json"), b"{}").unwrap();
    assert_eq!(
        record.verify_dir(&dir).unwrap_err().rule,
        rules::TASK_SOURCE
    );

    fs::write(dir.join("task.json"), &task_bytes).unwrap();
    fs::remove_file(&task_file).unwrap();
    record
        .verify_dir(&dir)
        .expect("recovery does not depend on the original task file");
}

#[test]
fn run_ids_use_the_shared_format() {
    let record = valid_submitted();
    assert!(ids::parse_record_id(&record.run_id).is_some());
    assert!(record
        .candidate
        .as_ref()
        .unwrap()
        .sha256
        .starts_with(DIGEST_PREFIX));
}
