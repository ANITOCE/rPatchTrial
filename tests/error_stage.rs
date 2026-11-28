//! T006: stage spellings, stage→code tables and `StageError` shape.

use rpatchtrial::error::{ErrorCode, Stage, StageError};

fn codes_of(stage: Stage) -> Vec<ErrorCode> {
    stage.codes().to_vec()
}

fn stages_of(code: ErrorCode) -> Vec<Stage> {
    code.stages().to_vec()
}

#[test]
fn stage_spellings_match_contract() {
    let expected = [
        (Stage::AgentInput, "agent-input"),
        (Stage::TaskInput, "task-input"),
        (Stage::PatchScope, "patch-scope"),
        (Stage::PatchApply, "patch-apply"),
        (Stage::ModelService, "model-service"),
        (Stage::ToolEnvironment, "tool-environment"),
        (Stage::Environment, "environment"),
        (Stage::GradingTimeout, "grading-timeout"),
        (Stage::GradingIncomplete, "grading-incomplete"),
        (Stage::RegradeInput, "regrade-input"),
        (Stage::Internal, "internal"),
    ];

    assert_eq!(Stage::ALL.len(), expected.len());
    for (index, (stage, slug)) in expected.iter().enumerate() {
        assert_eq!(Stage::ALL[index], *stage, "Stage::ALL order");
        assert_eq!(stage.as_str(), *slug, "Stage::as_str");
        assert_eq!(Stage::from_slug(slug), Some(*stage), "Stage::from_slug");
        assert_eq!(
            serde_json::to_string(stage).ok(),
            Some(format!("\"{slug}\"")),
            "serde spelling for {slug}"
        );
        assert_eq!(
            serde_json::from_str::<Stage>(&format!("\"{slug}\"")).ok(),
            Some(*stage)
        );
        assert_eq!(stage.to_string(), *slug);
    }
}

#[test]
fn stage_rejects_unknown_spellings() {
    for bogus in ["", "task_input", "Task-Input", "patch", "internal-error"] {
        assert_eq!(Stage::from_slug(bogus), None, "accepted {bogus:?}");
        assert_eq!(
            serde_json::from_str::<Stage>(&format!("\"{bogus}\"")).ok(),
            None
        );
    }
}

#[test]
fn stage_code_tables_match_contract() {
    assert_eq!(
        codes_of(Stage::TaskInput),
        vec![
            ErrorCode::TaskParse,
            ErrorCode::TaskSchema,
            ErrorCode::TaskUnreadable,
            ErrorCode::BaselineMissing,
            ErrorCode::BaselineUnreachable,
            ErrorCode::ImageMissing,
            ErrorCode::ImagePlatformMismatch,
            ErrorCode::TestsDigestMismatch,
            ErrorCode::MaterialsMissing,
            ErrorCode::AnchorInvalid,
        ]
    );
    assert_eq!(
        codes_of(Stage::AgentInput),
        vec![ErrorCode::RunConfigParse, ErrorCode::RunConfigSchema]
    );
    assert_eq!(
        codes_of(Stage::ModelService),
        vec![
            ErrorCode::ModelUnavailable,
            ErrorCode::ModelAuth,
            ErrorCode::ModelQuota,
            ErrorCode::ModelRateLimited,
            ErrorCode::ModelResponse,
        ]
    );
    assert_eq!(
        codes_of(Stage::ToolEnvironment),
        vec![ErrorCode::ToolEnvironment]
    );
    assert_eq!(codes_of(Stage::PatchScope), vec![ErrorCode::PathNotAllowed]);
    assert_eq!(
        codes_of(Stage::PatchApply),
        vec![ErrorCode::PatchApplyFailed]
    );
    assert_eq!(
        codes_of(Stage::Environment),
        vec![
            ErrorCode::DockerUnavailable,
            ErrorCode::ImageUnavailable,
            ErrorCode::ImagePlatformMismatch,
            ErrorCode::ContainerStartFailed,
            ErrorCode::ReadinessTimeout,
            ErrorCode::MaterialsNotReadonly,
            ErrorCode::MaterialsCopyFailed,
            ErrorCode::BaselineCheckoutMismatch,
        ]
    );
    assert_eq!(codes_of(Stage::GradingTimeout), vec![ErrorCode::Timeout]);
    assert_eq!(
        codes_of(Stage::GradingIncomplete),
        vec![
            ErrorCode::MissingCheck,
            ErrorCode::DuplicateCheck,
            ErrorCode::UnknownCheck,
            ErrorCode::CheckOrderMismatch,
            ErrorCode::MalformedResult,
            ErrorCode::ResultReadTimeout,
            ErrorCode::EntrypointNonzero,
        ]
    );
    assert_eq!(
        codes_of(Stage::RegradeInput),
        vec![
            ErrorCode::RecordUnreadable,
            ErrorCode::RecordIdMismatch,
            ErrorCode::TaskSourceMissing,
            ErrorCode::SnapshotMissing,
            ErrorCode::SnapshotDigestMismatch,
            ErrorCode::SnapshotMismatch,
            ErrorCode::CandidateMissing,
            ErrorCode::CandidateMismatch,
            ErrorCode::ExpectationMismatch,
            ErrorCode::BaselineMissing,
            ErrorCode::BaselineUnreachable,
            ErrorCode::ImageMissing,
            ErrorCode::ImagePlatformMismatch,
            ErrorCode::TestsDigestMismatch,
            ErrorCode::PathUnresolved,
        ]
    );
    assert_eq!(
        codes_of(Stage::Internal),
        vec![
            ErrorCode::RecordLockConflict,
            ErrorCode::Internal,
            ErrorCode::CommitUnconfirmed
        ]
    );
}

#[test]
fn error_code_spellings_and_round_trip() {
    let expected = [
        "run-config-parse",
        "run-config-schema",
        "model-unavailable",
        "model-auth",
        "model-quota",
        "model-rate-limited",
        "model-response",
        "tool-environment",
        "commit-unconfirmed",
        "task-parse",
        "task-schema",
        "task-unreadable",
        "baseline-missing",
        "baseline-unreachable",
        "image-missing",
        "image-platform-mismatch",
        "tests-digest-mismatch",
        "materials-missing",
        "anchor-invalid",
        "path-not-allowed",
        "patch-apply-failed",
        "docker-unavailable",
        "image-unavailable",
        "container-start-failed",
        "readiness-timeout",
        "materials-not-readonly",
        "materials-copy-failed",
        "baseline-checkout-mismatch",
        "timeout",
        "missing-check",
        "duplicate-check",
        "unknown-check",
        "check-order-mismatch",
        "malformed-result",
        "result-read-timeout",
        "entrypoint-nonzero",
        "record-unreadable",
        "record-id-mismatch",
        "task-source-missing",
        "snapshot-missing",
        "snapshot-digest-mismatch",
        "snapshot-mismatch",
        "candidate-missing",
        "candidate-mismatch",
        "expectation-mismatch",
        "path-unresolved",
        "record-lock-conflict",
        "internal",
    ];

    assert_eq!(ErrorCode::ALL.len(), expected.len());
    for (index, slug) in expected.iter().enumerate() {
        let code = ErrorCode::ALL[index];
        assert_eq!(code.as_str(), *slug, "ErrorCode::as_str");
        assert_eq!(
            ErrorCode::from_slug(slug),
            Some(code),
            "ErrorCode::from_slug"
        );
        assert_eq!(
            serde_json::to_string(&code).ok(),
            Some(format!("\"{slug}\"")),
            "serde spelling for {slug}"
        );
    }

    let unique: std::collections::BTreeSet<&str> = expected.iter().copied().collect();
    assert_eq!(
        unique.len(),
        expected.len(),
        "error code spellings are unique"
    );

    for bogus in ["", "Task-Parse", "missing_check", "not-a-code"] {
        assert_eq!(ErrorCode::from_slug(bogus), None, "accepted {bogus:?}");
    }
}

#[test]
fn code_stage_membership_matches_contract() {
    assert_eq!(stages_of(ErrorCode::TaskParse), vec![Stage::TaskInput]);
    assert_eq!(stages_of(ErrorCode::AnchorInvalid), vec![Stage::TaskInput]);
    assert_eq!(
        stages_of(ErrorCode::PathNotAllowed),
        vec![Stage::PatchScope]
    );
    assert_eq!(
        stages_of(ErrorCode::PatchApplyFailed),
        vec![Stage::PatchApply]
    );
    assert_eq!(
        stages_of(ErrorCode::DockerUnavailable),
        vec![Stage::Environment]
    );
    assert_eq!(
        stages_of(ErrorCode::ContainerStartFailed),
        vec![Stage::Environment]
    );
    assert_eq!(
        stages_of(ErrorCode::ReadinessTimeout),
        vec![Stage::Environment]
    );
    assert_eq!(stages_of(ErrorCode::Timeout), vec![Stage::GradingTimeout]);
    assert_eq!(
        stages_of(ErrorCode::DuplicateCheck),
        vec![Stage::GradingIncomplete]
    );
    assert_eq!(
        stages_of(ErrorCode::EntrypointNonzero),
        vec![Stage::GradingIncomplete]
    );
    assert_eq!(
        stages_of(ErrorCode::ExpectationMismatch),
        vec![Stage::RegradeInput]
    );
    assert_eq!(stages_of(ErrorCode::Internal), vec![Stage::Internal]);
    assert_eq!(
        stages_of(ErrorCode::RecordLockConflict),
        vec![Stage::Internal]
    );
    assert_eq!(
        stages_of(ErrorCode::CommitUnconfirmed),
        vec![Stage::Internal]
    );

    assert_eq!(
        stages_of(ErrorCode::ImagePlatformMismatch),
        vec![Stage::TaskInput, Stage::Environment, Stage::RegradeInput]
    );
    for shared in [
        ErrorCode::BaselineMissing,
        ErrorCode::BaselineUnreachable,
        ErrorCode::ImageMissing,
        ErrorCode::TestsDigestMismatch,
    ] {
        assert_eq!(
            stages_of(shared),
            vec![Stage::TaskInput, Stage::RegradeInput],
            "shared code {shared}"
        );
    }
}

#[test]
fn every_code_is_listed_by_a_stage_and_vice_versa() {
    for code in ErrorCode::ALL {
        let stages = stages_of(code);
        assert!(!stages.is_empty(), "{code:?} belongs to no stage");
        for stage in stages {
            assert!(
                codes_of(stage).contains(&code),
                "{stage:?} does not list {code:?}"
            );
        }
        for stage in Stage::ALL {
            if codes_of(stage).contains(&code) {
                assert!(
                    stages_of(code).contains(&stage),
                    "{code:?} does not list {stage:?}"
                );
            }
        }
    }
}

#[test]
fn phase_and_patch_stages_are_classified() {
    for stage in Stage::ALL {
        let patch = matches!(stage, Stage::PatchScope | Stage::PatchApply);
        assert_eq!(stage.is_patch_failure(), patch, "{stage:?}");
        assert_eq!(stage.is_phase_error(), !patch, "{stage:?}");
    }
}

#[test]
fn stage_error_serializes_stage_code_and_message() {
    let error = StageError::new(
        Stage::Environment,
        ErrorCode::ReadinessTimeout,
        "readiness probe exceeded 10s",
    );
    assert_eq!(
        serde_json::to_value(&error).ok(),
        Some(serde_json::json!({
            "stage": "environment",
            "code": "readiness-timeout",
            "message": "readiness probe exceeded 10s"
        }))
    );
    assert_eq!(error.stage, Stage::Environment);
    assert_eq!(error.code, Some(ErrorCode::ReadinessTimeout));
    assert!(error.to_string().contains("environment"));
    assert!(error.to_string().contains("readiness probe exceeded 10s"));

    let without_code = StageError::without_code(Stage::Internal, "boom");
    assert_eq!(without_code.code, None);
    assert_eq!(
        serde_json::to_value(&without_code).ok(),
        Some(serde_json::json!({
            "stage": "internal",
            "code": null,
            "message": "boom"
        }))
    );
}
