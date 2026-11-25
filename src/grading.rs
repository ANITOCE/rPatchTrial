//! Grading orchestration and check-result alignment.
//!
//! `grade` runs the full pipeline; [`align_results`] performs the cross-checks
//! between the grader's result file and the task's `expectedChecks`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::digest;
use crate::docker::{
    self, CleanupResult, CommandFailure, ContainerId, ContainerRunner, ContainerSpec, ExecOutput,
    TimeoutPhase, GRADING_ROOT,
};
use crate::error::{ErrorCode, Result, Stage, StageError};
use crate::gitrepo;
use crate::ids;
use crate::patch;
use crate::record::{
    self, Artifacts, Candidate, CheckResult, CheckStatus, Config, EnvironmentFacts, GradeRecord,
    Outcome, RecordError, RecordKind, Timing,
};
use crate::task::{self, CheckKind, ExpectedCheck, TaskRecord, RESULTS_PLACEHOLDER};

/// Default records root when `--records-dir` is omitted.
pub const DEFAULT_RECORDS_DIR: &str = "runs";

/// Artifact file names relative to the record directory.
const RESULTS_ARTIFACT: &str = "results.jsonl";
const PATCH_ARTIFACT: &str = "candidate.patch";
const TASK_SNAPSHOT_ARTIFACT: &str = "task.json";
const STDOUT_ARTIFACT: &str = "stdout.log";
const STDERR_ARTIFACT: &str = "stderr.log";

/// Task id used in record identifiers before the task file is parsed.
const UNKNOWN_TASK_ID: &str = "unknown";

/// Candidate selection for `grade`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CandidateInput {
    /// `--baseline`, or a blank patch file.
    Baseline,
    /// `--candidate <patch-file>` with non-blank content.
    Patch(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GradeRequest {
    pub task_file: PathBuf,
    pub candidate: CandidateInput,
    pub records_dir: PathBuf,
    pub timeout_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GradeOutcome {
    pub record: GradeRecord,
    pub record_dir: PathBuf,
    pub exit_code: i32,
}

/// Inputs for `regrade`: the saved record plus the operator's expectations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegradeRequest {
    pub record_dir: PathBuf,
    pub expect_baseline: String,
    pub expect_image: String,
    pub expect_tests: String,
    pub records_dir: PathBuf,
    pub timeout_seconds: Option<u64>,
}

/// Regrades a saved record with operator-provided expectations.
pub fn regrade(_request: &RegradeRequest, _runner: &dyn ContainerRunner) -> Result<GradeOutcome> {
    Err(StageError::new(
        Stage::Internal,
        ErrorCode::Internal,
        "regrade is not implemented yet",
    ))
}

/// Runs one grade end to end.
///
/// Every exit path writes a record except the fatal record-write failure that
/// maps to exit code 70. A locked records directory is also returned as an
/// error (`internal`/`record-lock-conflict`, exit code 2).
pub fn grade(request: &GradeRequest, runner: &dyn ContainerRunner) -> Result<GradeOutcome> {
    let started_at = SystemTime::now();
    let started = Instant::now();
    let created_at = ids::format_utc(started_at);
    let _lock = record::lock_record_dir(&request.records_dir)?;

    let anchor = task_anchor(&request.task_file);
    let loaded = match task::load_task(&request.task_file) {
        Ok(loaded) => loaded,
        Err(error) => {
            let mut files = Vec::new();
            if let Ok(bytes) = fs::read(&request.task_file) {
                files.push(PendingArtifact::evidence(TASK_SNAPSHOT_ARTIFACT, bytes));
            }
            let record_id = ids::new_record_id(UNKNOWN_TASK_ID)?;
            let dir = record::record_dir(&request.records_dir, &record_id);
            let mut record = base_record(record_id, created_at.clone());
            record.task_source = anchor;
            apply_failure(&mut record, &error);
            return complete(record, &dir, files, started_at, started);
        }
    };

    let task = loaded.task.clone();
    let effective_timeout = request
        .timeout_seconds
        .unwrap_or(task.timeouts.grading_seconds);
    let record_id = ids::new_record_id(&task.task_id)?;
    let record_dir = record::record_dir(&request.records_dir, &record_id);

    let mut record = base_record(record_id, created_at.clone());
    record.task_source = Some(loaded.source.clone());
    record.task = Some(record::TaskSnapshot::from_task(&task));
    record.config = Config::seconds(effective_timeout);
    record.checks = unexecuted_checks(&task.expected_checks);

    let mut files = Vec::new();
    if let Ok(bytes) = fs::read(&loaded.paths.task_file) {
        files.push(PendingArtifact::evidence(TASK_SNAPSHOT_ARTIFACT, bytes));
    }

    let candidate_state = match read_candidate(request) {
        Ok(state) => state,
        Err(error) => {
            apply_failure(&mut record, &error);
            return complete(record, &record_dir, files, started_at, started);
        }
    };
    record.candidate = Some(candidate_state.candidate());
    if let CandidateState::Patch { bytes, .. } = &candidate_state {
        files.push(PendingArtifact::new(
            PATCH_ARTIFACT,
            ArtifactField::Patch,
            bytes.clone(),
        ));
    }

    if let Err(error) = gitrepo::verify_baseline(&loaded.paths.repository, &task.baseline.commit)
        .and_then(|()| task.verify_files(&request.task_file).map(|_| ()))
    {
        apply_failure(&mut record, &error);
        return complete(record, &record_dir, files, started_at, started);
    }

    let image = match runner.inspect_image(&task.image.reference) {
        Ok(image) => image,
        Err(failure) => {
            apply_failure(&mut record, &docker::inspect_error(failure));
            return complete(record, &record_dir, files, started_at, started);
        }
    };
    if !image_carries_digest(&image, &task.image.digest) {
        apply_failure(
            &mut record,
            &StageError::new(
                Stage::Environment,
                ErrorCode::ImageUnavailable,
                format!(
                    "local image {} does not carry {}",
                    task.image.reference, task.image.digest
                ),
            ),
        );
        return complete(record, &record_dir, files, started_at, started);
    }
    if let Err(error) = image.verify_platform() {
        record.environment.image_id = Some(image.id.clone());
        record.environment.image_platform = Some(image.platform.clone());
        apply_failure(&mut record, &error);
        return complete(record, &record_dir, files, started_at, started);
    }

    if let CandidateState::Patch { bytes, .. } = &candidate_state {
        if let Err(error) = patch::check_patch_scope(bytes, &task.allowed_paths) {
            apply_failure(&mut record, &error);
            return complete(record, &record_dir, files, started_at, started);
        }
    }

    record.environment.image_id = Some(image.id);
    record.environment.image_platform = Some(image.platform);
    record.environment.baseline_sha = Some(task.baseline.commit.clone());
    let docker_environment = runner.environment();
    record.environment.docker_context = docker_environment.context;
    record.environment.docker_server_version = docker_environment.server_version;

    let spec = ContainerSpec::new(pinned_reference(&task.image.reference, &task.image.digest));
    let container = match runner.start(&spec) {
        Ok(container) => container,
        Err(failure) => {
            apply_failure(&mut record, &docker::start_error(failure));
            return complete(record, &record_dir, files, started_at, started);
        }
    };
    record.environment.container_id = Some(container.0.clone());

    if let Err(error) = docker::wait_ready(
        runner,
        &container,
        docker::timeout_for(TimeoutPhase::Readiness),
    ) {
        return fail_container(
            record,
            &record_dir,
            files,
            started_at,
            started,
            runner,
            &container,
            error,
        );
    }

    let staging = match StagingDir::create(&record.record_id) {
        Ok(staging) => staging,
        Err(error) => {
            return fail_container(
                record,
                &record_dir,
                files,
                started_at,
                started,
                runner,
                &container,
                error,
            )
        }
    };
    let bundle = staging.path().join("baseline.bundle");
    if let Err(error) = gitrepo::create_bundle(&loaded.paths.repository, &bundle) {
        return fail_container(
            record,
            &record_dir,
            files,
            started_at,
            started,
            runner,
            &container,
            error,
        );
    }

    if let Err(error) = copy_inputs(
        runner,
        &container,
        &loaded.paths.materials_dir,
        &bundle,
        &candidate_state,
    ) {
        return fail_container(
            record,
            &record_dir,
            files,
            started_at,
            started,
            runner,
            &container,
            error,
        );
    }

    if let Err(error) = docker::verify_materials_readonly(runner, &container) {
        return fail_container(
            record,
            &record_dir,
            files,
            started_at,
            started,
            runner,
            &container,
            error,
        );
    }

    if let Err(error) = checkout_baseline(runner, &container, &task) {
        return fail_container(
            record,
            &record_dir,
            files,
            started_at,
            started,
            runner,
            &container,
            error,
        );
    }

    if matches!(candidate_state, CandidateState::Patch { .. }) {
        if let Err(error) = apply_patch(runner, &container, &task) {
            return fail_container(
                record,
                &record_dir,
                files,
                started_at,
                started,
                runner,
                &container,
                error,
            );
        }
    }

    let grading_timeout =
        docker::grading_timeout(task.timeouts.grading_seconds, request.timeout_seconds);
    let command = substitute_results(&task.grading.entrypoint, &task.grading.results_path);
    let execution = match runner.exec(&container, &command, grading_timeout) {
        Ok(output) => output,
        Err(CommandFailure::TimedOut) => {
            let error = StageError::new(
                Stage::GradingTimeout,
                ErrorCode::Timeout,
                format!(
                    "grading exceeded its {}s deadline",
                    grading_timeout.as_secs()
                ),
            );
            return fail_container(
                record,
                &record_dir,
                files,
                started_at,
                started,
                runner,
                &container,
                error,
            );
        }
        Err(failure) => {
            let error = StageError::new(
                Stage::GradingIncomplete,
                ErrorCode::EntrypointNonzero,
                format!("grading entrypoint could not run: {failure:?}"),
            );
            return fail_container(
                record,
                &record_dir,
                files,
                started_at,
                started,
                runner,
                &container,
                error,
            );
        }
    };

    files.push(PendingArtifact::new(
        STDOUT_ARTIFACT,
        ArtifactField::Stdout,
        execution.stdout.clone().into_bytes(),
    ));
    files.push(PendingArtifact::new(
        STDERR_ARTIFACT,
        ArtifactField::Stderr,
        execution.stderr.clone().into_bytes(),
    ));

    // A non-zero entrypoint is always `grading-incomplete`/`entrypoint-nonzero`,
    // even when the result file is complete or unreadable.
    if execution.status != 0 {
        if let Ok(results) = runner.read_file(&container, &task.grading.results_path) {
            let parsed = parse_results(&results);
            let alignment = align_results(&task.expected_checks, &parsed.rows);
            record.checks = alignment.checks;
            files.push(PendingArtifact::new(
                RESULTS_ARTIFACT,
                ArtifactField::Results,
                results,
            ));
        } else {
            record.checks = Vec::new();
        }
        let error = StageError::new(
            Stage::GradingIncomplete,
            ErrorCode::EntrypointNonzero,
            format!("grading entrypoint exited {}", execution.status),
        );
        return fail_container(
            record,
            &record_dir,
            files,
            started_at,
            started,
            runner,
            &container,
            error,
        );
    }

    let results = match runner.read_file(&container, &task.grading.results_path) {
        Ok(bytes) => bytes,
        Err(failure) => {
            record.checks = Vec::new();
            let error = docker::result_read_error(failure);
            return fail_container(
                record,
                &record_dir,
                files,
                started_at,
                started,
                runner,
                &container,
                error,
            );
        }
    };
    files.push(PendingArtifact::new(
        RESULTS_ARTIFACT,
        ArtifactField::Results,
        results.clone(),
    ));

    let parsed = parse_results(&results);
    let alignment = align_results(&task.expected_checks, &parsed.rows);
    record.checks = alignment.checks;

    let failure = parsed.failure.or(alignment.failure);

    if let Some(error) = failure {
        return fail_container(
            record,
            &record_dir,
            files,
            started_at,
            started,
            runner,
            &container,
            error,
        );
    }

    if !record
        .checks
        .iter()
        .all(|check| check.executed && check.status.is_some())
    {
        let error = StageError::new(
            Stage::GradingIncomplete,
            ErrorCode::MissingCheck,
            "grading results did not cover every expected check",
        );
        return fail_container(
            record,
            &record_dir,
            files,
            started_at,
            started,
            runner,
            &container,
            error,
        );
    }

    record.outcome = if record
        .checks
        .iter()
        .all(|check| check.status == Some(CheckStatus::Pass))
    {
        Outcome::Passed
    } else {
        Outcome::Failed
    };
    record.stage = None;
    record.error = None;

    let cleanup = CleanupResult::from_remove(runner.remove(&container));
    docker::apply_cleanup(&mut record, &cleanup);
    complete(record, &record_dir, files, started_at, started)
}

/// One parsed line of the grader's result file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawCheckResult {
    pub id: String,
    /// `None` when the status token is unknown (`malformed-result`).
    pub status: Option<CheckStatus>,
    pub detail: Option<String>,
}

/// Parsed JSONL result file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedResults {
    /// Rows read before any failure, in file order.
    pub rows: Vec<RawCheckResult>,
    /// `grading-incomplete` / `malformed-result` when a line could not be parsed.
    pub failure: Option<StageError>,
}

/// Parses the JSONL result file.
///
/// Blank lines are ignored. Invalid JSON or a missing `id` stops parsing and
/// sets `failure` to `grading-incomplete` / `malformed-result`.
pub fn parse_results(bytes: &[u8]) -> ParsedResults {
    let mut rows = Vec::new();
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => {
            return ParsedResults {
                rows,
                failure: Some(malformed(format!("result file is not UTF-8: {error}"))),
            }
        }
    };
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let value: serde_json::Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(error) => {
                return ParsedResults {
                    rows,
                    failure: Some(malformed(format!(
                        "result line {} is not valid JSON: {error}",
                        index + 1
                    ))),
                }
            }
        };
        let id = value
            .get("id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty());
        let Some(id) = id else {
            return ParsedResults {
                rows,
                failure: Some(malformed(format!("result line {} has no id", index + 1))),
            };
        };
        rows.push(RawCheckResult {
            id: id.to_string(),
            status: value
                .get("status")
                .and_then(serde_json::Value::as_str)
                .and_then(parse_status),
            detail: value
                .get("detail")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
        });
    }
    ParsedResults {
        rows,
        failure: None,
    }
}

fn parse_status(value: &str) -> Option<CheckStatus> {
    match value {
        "pass" => Some(CheckStatus::Pass),
        "fail" => Some(CheckStatus::Fail),
        _ => None,
    }
}

fn malformed(message: impl Into<String>) -> StageError {
    StageError::new(
        Stage::GradingIncomplete,
        ErrorCode::MalformedResult,
        message,
    )
}

/// Aligned checks plus the first inconsistency found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alignment {
    /// One entry per expected check, in expected order.
    pub checks: Vec<CheckResult>,
    /// `grading-incomplete` failure, if any.
    pub failure: Option<StageError>,
}

/// Aligns parsed results with `expected`.
///
/// - Unknown status → `grading-incomplete` / `malformed-result`
/// - Repeated id → `grading-incomplete` / `duplicate-check`
/// - Unknown id → `grading-incomplete` / `unknown-check`
/// - Missing id → `grading-incomplete` / `missing-check`
/// - Different order → `grading-incomplete` / `check-order-mismatch`
///
/// The returned checks always follow `expected` order, with `kind` copied from
/// the task. Duplicate/unknown/order failures keep the executed results so the
/// record can retain evidence.
pub fn align_results(expected: &[ExpectedCheck], actual: &[RawCheckResult]) -> Alignment {
    let mut checks = unexecuted_checks(expected);
    let positions: HashMap<&str, usize> = expected
        .iter()
        .enumerate()
        .map(|(index, check)| (check.id.as_str(), index))
        .collect();
    let mut known_order: Vec<&str> = Vec::new();
    let mut malformed_status = false;
    let mut duplicate = false;
    let mut unknown = false;

    for row in actual {
        let Some(status) = row.status else {
            malformed_status = true;
            continue;
        };
        let Some(&index) = positions.get(row.id.as_str()) else {
            unknown = true;
            continue;
        };
        if checks[index].executed {
            duplicate = true;
            continue;
        }
        checks[index].executed = true;
        checks[index].status = Some(status);
        checks[index].detail = row.detail.clone();
        known_order.push(row.id.as_str());
    }

    let failure = if malformed_status {
        Some(malformed("grading results contain an unknown status"))
    } else if duplicate {
        Some(incomplete(
            ErrorCode::DuplicateCheck,
            "grading results repeat a check id",
        ))
    } else if unknown {
        Some(incomplete(
            ErrorCode::UnknownCheck,
            "grading results contain an unknown check id",
        ))
    } else if checks.iter().any(|check| !check.executed) {
        Some(incomplete(
            ErrorCode::MissingCheck,
            "grading results are missing an expected check",
        ))
    } else if known_order
        != expected
            .iter()
            .map(|check| check.id.as_str())
            .collect::<Vec<_>>()
    {
        Some(incomplete(
            ErrorCode::CheckOrderMismatch,
            "grading results are not in expected check order",
        ))
    } else {
        None
    };

    Alignment { checks, failure }
}

fn incomplete(code: ErrorCode, message: impl Into<String>) -> StageError {
    StageError::new(Stage::GradingIncomplete, code, message)
}

/// Convenience: builds a not-executed check list from `expected`.
pub fn unexecuted_checks(expected: &[ExpectedCheck]) -> Vec<CheckResult> {
    expected
        .iter()
        .map(|check| CheckResult::not_executed(check.id.clone(), check.kind))
        .collect()
}

/// Convenience: the check kind for an expected id.
pub fn expected_kind(expected: &[ExpectedCheck], id: &str) -> Option<CheckKind> {
    expected
        .iter()
        .find(|check| check.id == id)
        .map(|check| check.kind)
}

enum CandidateState {
    Baseline,
    Patch { path: PathBuf, bytes: Vec<u8> },
}

impl CandidateState {
    fn candidate(&self) -> Candidate {
        match self {
            CandidateState::Baseline => Candidate::baseline(),
            CandidateState::Patch { path, bytes } => Candidate::patch(
                file_name(path),
                digest::sha256_digest(bytes),
                bytes.len() as u64,
            ),
        }
    }
}

fn read_candidate(request: &GradeRequest) -> Result<CandidateState> {
    match &request.candidate {
        CandidateInput::Baseline => Ok(CandidateState::Baseline),
        CandidateInput::Patch(path) => {
            let bytes = fs::read(path).map_err(|error| {
                StageError::new(
                    Stage::TaskInput,
                    ErrorCode::TaskUnreadable,
                    format!("cannot read candidate patch {}: {error}", path.display()),
                )
            })?;
            if patch::is_blank_patch(&bytes) {
                Ok(CandidateState::Baseline)
            } else {
                Ok(CandidateState::Patch {
                    path: path.clone(),
                    bytes,
                })
            }
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

pub fn image_carries_digest(image: &docker::ImageInspect, expected: &str) -> bool {
    image
        .repo_digests
        .iter()
        .any(|entry| match entry.split_once('@') {
            Some((_, digest)) => digest == expected,
            None => entry == expected,
        })
}

fn pinned_reference(reference: &str, digest: &str) -> String {
    if reference.contains('@') {
        reference.to_string()
    } else {
        format!("{reference}@{digest}")
    }
}

fn substitute_results(entrypoint: &[String], results_path: &str) -> Vec<String> {
    entrypoint
        .iter()
        .map(|item| {
            if item == RESULTS_PLACEHOLDER {
                results_path.to_string()
            } else {
                item.clone()
            }
        })
        .collect()
}

fn copy_inputs(
    runner: &dyn ContainerRunner,
    container: &ContainerId,
    materials_dir: &Path,
    bundle: &Path,
    candidate: &CandidateState,
) -> Result<()> {
    runner
        .copy_in(
            container,
            bundle,
            &format!("{GRADING_ROOT}/baseline.bundle"),
        )
        .map_err(docker::copy_error)?;
    if let CandidateState::Patch { path, .. } = candidate {
        runner
            .copy_in(container, path, &format!("{GRADING_ROOT}/candidate.patch"))
            .map_err(docker::copy_error)?;
    }
    let entries = fs::read_dir(materials_dir).map_err(|error| {
        StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!(
                "cannot read grading materials {}: {error}",
                materials_dir.display()
            ),
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            StageError::new(
                Stage::Internal,
                ErrorCode::Internal,
                format!(
                    "cannot read grading materials entry in {}: {error}",
                    materials_dir.display()
                ),
            )
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        runner
            .copy_in(container, &entry.path(), &format!("{GRADING_ROOT}/{name}"))
            .map_err(docker::copy_error)?;
    }
    Ok(())
}

fn checkout_baseline(
    runner: &dyn ContainerRunner,
    container: &ContainerId,
    task: &TaskRecord,
) -> Result<()> {
    let worktree = task.grading.worktree.as_str();
    let commit = task.baseline.commit.as_str();
    let timeout = docker::timeout_for(TimeoutPhase::Copy);
    let steps: [Vec<String>; 3] = [
        vec![
            "git".to_string(),
            "clone".to_string(),
            "-q".to_string(),
            format!("{GRADING_ROOT}/baseline.bundle"),
            worktree.to_string(),
        ],
        vec![
            "git".to_string(),
            "-C".to_string(),
            worktree.to_string(),
            "cat-file".to_string(),
            "-e".to_string(),
            format!("{commit}^{{commit}}"),
        ],
        vec![
            "git".to_string(),
            "-C".to_string(),
            worktree.to_string(),
            "checkout".to_string(),
            "--detach".to_string(),
            commit.to_string(),
        ],
    ];
    for command in steps {
        exec_checkout(runner, container, &command, timeout)?;
    }
    let head = exec_checkout(
        runner,
        container,
        &[
            "git".to_string(),
            "-C".to_string(),
            worktree.to_string(),
            "rev-parse".to_string(),
            "HEAD".to_string(),
        ],
        timeout,
    )?;
    let resolved = head.stdout.trim();
    if !resolved.eq_ignore_ascii_case(commit) {
        return Err(checkout_mismatch(format!(
            "checked out HEAD {resolved:?} does not equal baseline {commit}"
        )));
    }
    Ok(())
}

fn exec_checkout(
    runner: &dyn ContainerRunner,
    container: &ContainerId,
    command: &[String],
    timeout: Duration,
) -> Result<ExecOutput> {
    match runner.exec(container, command, timeout) {
        Ok(output) if output.status == 0 => Ok(output),
        Ok(output) => Err(checkout_mismatch(format!(
            "{} exited {}",
            command.join(" "),
            output.status
        ))),
        Err(failure) => Err(checkout_mismatch(format!(
            "{} failed: {failure:?}",
            command.join(" ")
        ))),
    }
}

fn checkout_mismatch(message: impl Into<String>) -> StageError {
    StageError::new(
        Stage::Environment,
        ErrorCode::BaselineCheckoutMismatch,
        message,
    )
}

fn apply_patch(
    runner: &dyn ContainerRunner,
    container: &ContainerId,
    task: &TaskRecord,
) -> Result<()> {
    let command = vec![
        "git".to_string(),
        "-C".to_string(),
        task.grading.worktree.clone(),
        "apply".to_string(),
        "--whitespace=nowarn".to_string(),
        format!("{GRADING_ROOT}/candidate.patch"),
    ];
    let result = runner.exec(container, &command, docker::timeout_for(TimeoutPhase::Copy));
    match result {
        Ok(output) if output.status == 0 => Ok(()),
        Ok(output) => Err(patch_apply_error(format!(
            "git apply exited {}: {}",
            output.status,
            output.stderr.trim()
        ))),
        Err(failure) => Err(patch_apply_error(format!(
            "git apply could not run: {failure:?}"
        ))),
    }
}

fn patch_apply_error(message: impl Into<String>) -> StageError {
    StageError::new(Stage::PatchApply, ErrorCode::PatchApplyFailed, message)
}

#[allow(clippy::too_many_arguments)]
fn fail_container(
    mut record: GradeRecord,
    record_dir: &Path,
    files: Vec<PendingArtifact>,
    started_at: SystemTime,
    started: Instant,
    runner: &dyn ContainerRunner,
    container: &ContainerId,
    error: StageError,
) -> Result<GradeOutcome> {
    let cleanup = CleanupResult::from_remove(runner.remove(container));
    docker::apply_cleanup(&mut record, &cleanup);
    apply_failure(&mut record, &error);
    complete(record, record_dir, files, started_at, started)
}

fn base_record(record_id: String, created_at: String) -> GradeRecord {
    GradeRecord {
        schema_version: 1,
        record_id,
        kind: RecordKind::Grade,
        created_at: created_at.clone(),
        task_source: None,
        task: None,
        candidate: None,
        outcome: Outcome::Error,
        stage: None,
        checks: Vec::new(),
        error: None,
        timing: Timing::between(created_at.clone(), created_at, 0),
        environment: EnvironmentFacts::host_only(),
        config: Config::unresolved(),
        cleanup: record::Cleanup::not_attempted(),
        artifacts: Artifacts::at("."),
        warnings: Vec::new(),
        parent_record_id: None,
    }
}

fn apply_failure(record: &mut GradeRecord, error: &StageError) {
    record.outcome = if error.stage.is_patch_failure() {
        Outcome::Failed
    } else {
        Outcome::Error
    };
    record.stage = Some(error.stage);
    record.error = Some(RecordError {
        stage: error.stage,
        code: error.code,
        message: error.message.clone(),
    });
}

fn task_anchor(task_file: &Path) -> Option<record::TaskSource> {
    let file = if task_file.is_absolute() {
        task_file.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(task_file)
    };
    let base_dir = file.parent()?.to_path_buf();
    let digest = digest::file_digest(&file).ok()?;
    Some(record::TaskSource {
        file: file.to_string_lossy().into_owned(),
        base_dir: base_dir.to_string_lossy().into_owned(),
        digest: Some(digest),
    })
}

enum ArtifactField {
    Patch,
    Results,
    Stdout,
    Stderr,
    Evidence,
}

struct PendingArtifact {
    name: String,
    field: ArtifactField,
    bytes: Vec<u8>,
}

impl PendingArtifact {
    fn new(name: impl Into<String>, field: ArtifactField, bytes: Vec<u8>) -> Self {
        Self {
            name: name.into(),
            field,
            bytes,
        }
    }

    fn evidence(name: impl Into<String>, bytes: Vec<u8>) -> Self {
        Self::new(name, ArtifactField::Evidence, bytes)
    }
}

fn complete(
    mut record: GradeRecord,
    record_dir: &Path,
    files: Vec<PendingArtifact>,
    started_at: SystemTime,
    started: Instant,
) -> Result<GradeOutcome> {
    record.timing = Timing::between(
        ids::format_utc(started_at),
        ids::format_utc(SystemTime::now()),
        started.elapsed().as_millis() as u64,
    );

    if let Err(error) = fs::create_dir_all(record_dir) {
        return Err(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!(
                "cannot create record directory {}: {error}",
                record_dir.display()
            ),
        ));
    }
    for artifact in files {
        let path = record_dir.join(&artifact.name);
        match fs::write(&path, &artifact.bytes) {
            Ok(()) => match artifact.field {
                ArtifactField::Patch => record.artifacts.patch = Some(artifact.name),
                ArtifactField::Results => record.artifacts.results = Some(artifact.name),
                ArtifactField::Stdout => record.artifacts.stdout = Some(artifact.name),
                ArtifactField::Stderr => record.artifacts.stderr = Some(artifact.name),
                ArtifactField::Evidence => {}
            },
            Err(error) => record
                .warnings
                .push(format!("cannot write artifact {}: {error}", path.display())),
        }
    }

    record::write_record(record_dir, &record).map_err(|error| {
        StageError::new(
            Stage::Internal,
            error.code.unwrap_or(ErrorCode::Internal),
            format!("cannot write record: {}", error.message),
        )
    })?;
    let exit_code = crate::cli::exit_code_for(&record);
    Ok(GradeOutcome {
        record,
        record_dir: record_dir.to_path_buf(),
        exit_code,
    })
}

struct StagingDir {
    path: PathBuf,
}

impl StagingDir {
    fn create(record_id: &str) -> Result<Self> {
        let path =
            std::env::temp_dir().join(format!("rpatchtrial-{}-{record_id}", std::process::id()));
        fs::create_dir_all(&path).map_err(|error| {
            StageError::new(
                Stage::Internal,
                ErrorCode::Internal,
                format!(
                    "cannot create staging directory {}: {error}",
                    path.display()
                ),
            )
        })?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
