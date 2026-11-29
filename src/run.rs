//! End-to-end orchestration for `run`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use crate::agent::{run_agent, AgentLimits};
use crate::agent_tools::ContainerToolExecutor;
use crate::digest;
use crate::docker::{self, ContainerId, ContainerRunner, ContainerSpec, TimeoutPhase};
use crate::error::{ErrorCode, Result, Stage, StageError};
use crate::grading::{self, CandidateInput, GradeOutcome, GradeRequest};
use crate::ids;
use crate::model::{initial_messages, DeepSeekClient, ModelClient, ScriptedModel};
use crate::record::{self, TaskSnapshot};
use crate::run_config::{self, ResolvedConfig};
use crate::run_record::{
    self, AbsentReason, Artifacts, CandidateRecord, CleanupFacts, CommitRecord, EndReason,
    EnvironmentRecord, Exhausted, GradingBinding, GradingOutcome, RunCheck, RunError, RunRecord,
    RunTaskSource, RunTiming, Submission, ToolInterrupt, ToolRecord, Usage,
};
use crate::task::{self, LoadedTask, TaskRecord};

/// One `run` command invocation.
#[derive(Debug, Clone)]
pub struct RunRequest {
    pub task_file: PathBuf,
    pub config_file: PathBuf,
    pub records_dir: PathBuf,
    pub model_script: Option<PathBuf>,
}

/// A written run record and the process exit code.
#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub record: RunRecord,
    pub record_dir: PathBuf,
    pub exit_code: i32,
}

const UNKNOWN_TASK: &str = "unknown";
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(30);
const STAGING_DIR: &str = ".staging";

/// Runs one agent session end to end.
pub fn run(request: &RunRequest, runner: &dyn ContainerRunner) -> Result<RunOutcome> {
    if request.task_file.as_os_str().is_empty()
        || request.config_file.as_os_str().is_empty()
        || request.records_dir.as_os_str().is_empty()
    {
        return Err(StageError::new(
            Stage::AgentInput,
            ErrorCode::RunConfigSchema,
            "task, config and records directory must not be empty",
        ));
    }
    let config_bytes = fs::read(&request.config_file).map_err(|error| {
        StageError::new(
            Stage::AgentInput,
            ErrorCode::RunConfigParse,
            format!("cannot read {}: {error}", request.config_file.display()),
        )
    })?;
    let mut permissive = run_config::parse_config(
        &config_bytes,
        &task::Budgets {
            agent_wall_clock_seconds: u64::MAX,
            max_model_requests: u64::MAX,
        },
    )?;
    // Script mode is part of the command, not of the task, so the switch must
    // happen before any record can be written.
    if request.model_script.is_some() {
        permissive.use_scripted_model();
    }
    if let Some(script) = &request.model_script {
        let bytes = fs::read(script).map_err(|error| {
            StageError::new(
                Stage::AgentInput,
                ErrorCode::RunConfigParse,
                format!("cannot read model script {}: {error}", script.display()),
            )
        })?;
        ScriptedModel::from_bytes(&bytes)?;
    }

    let started_at = SystemTime::now();
    let started = Instant::now();
    let _root_lock = match run_record::lock_run_root(&request.records_dir) {
        Ok(lock) => lock,
        Err(error) if error.code == Some(ErrorCode::RecordLockConflict) => {
            return lock_conflict_outcome(request, permissive, &error, started_at, started);
        }
        Err(error) => return Err(error),
    };

    let task_bytes = fs::read(&request.task_file).ok();
    let task_id = task_bytes
        .as_deref()
        .and_then(|bytes| task::parse_task(bytes).ok())
        .map(|task| task.task_id)
        .unwrap_or_else(|| UNKNOWN_TASK.to_string());
    let run_id = ids::new_record_id(&task_id)?;
    let run_dir = request.records_dir.join(&run_id);
    fs::create_dir_all(&run_dir).map_err(|error| {
        StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("cannot create {}: {error}", run_dir.display()),
        )
    })?;
    let _run_lock = record::lock_record_dir(&run_dir)?;

    let created_at = ids::format_utc(started_at);
    let mut record = RunRecord::new(&run_id, created_at.clone(), permissive.clone());
    record.artifacts = Artifacts::at(run_dir.to_string_lossy().into_owned());
    record.environment = EnvironmentRecord::host_only();

    let Some(bytes) = task_bytes else {
        let error =
            task::read_task_file(&request.task_file).expect_err("the task file was unreadable");
        return fail_before_container(
            request,
            &run_dir,
            record,
            error,
            EndReason::InputFailure,
            started_at,
            started,
        );
    };
    let loaded = match task::load_task_bytes(&request.task_file, &bytes) {
        Ok(loaded) => loaded,
        Err(error) => {
            // A task that cannot be parsed has no snapshot, so invariant 14
            // forbids pointing taskSource at the bytes we failed to read.
            return fail_before_container(
                request,
                &run_dir,
                record,
                error,
                EndReason::InputFailure,
                started_at,
                started,
            );
        }
    };
    let mut config = run_config::parse_config(&config_bytes, &loaded.task.budgets)?;
    if request.model_script.is_some() {
        config.use_scripted_model();
    }
    record.config = config.clone();
    record.task_source = Some(RunTaskSource {
        file: loaded.source.file.clone(),
        base_dir: loaded.source.base_dir.clone(),
        digest: loaded
            .source
            .digest
            .clone()
            .unwrap_or_else(|| digest::sha256_digest(&bytes)),
    });
    record.task = Some(TaskSnapshot::from_task(&loaded.task));

    write_task_artifacts(&run_dir, &loaded, &config)?;
    record.artifacts.task = Some("task.json".to_string());
    record.artifacts.task_anchored = Some("task.anchored.json".to_string());

    if let Err(error) = verify_task(&loaded) {
        return fail_before_container(
            request,
            &run_dir,
            record,
            error,
            EndReason::InputFailure,
            started_at,
            started,
        );
    }
    // The problem statement is part of the task input (CLI §2 step 5), so it is
    // decoded before the credential is inspected: a broken task must produce
    // its record in both modes.
    let messages = match read_problem_statement(&loaded) {
        Ok(messages) => messages,
        Err(error) => {
            return fail_before_container(
                request,
                &run_dir,
                record,
                error,
                EndReason::InputFailure,
                started_at,
                started,
            );
        }
    };
    // The image digest and platform are validated with the task (CLI §2 step
    // 5), so a broken image is recorded even when the credential is missing.
    let image = match preflight_image(runner, &loaded.task) {
        Ok(image) => image,
        Err(error) => {
            return fail_before_container(
                request,
                &run_dir,
                record,
                error,
                EndReason::InputFailure,
                started_at,
                started,
            )
        }
    };
    let mut client: Box<dyn ModelClient> = match &request.model_script {
        Some(script) => Box::new(ScriptedModel::from_path(script)?),
        None => {
            let key = std::env::var(&config.model.api_key_env).unwrap_or_default();
            if key.is_empty() {
                // CLI contract order: the run root is locked and the task is
                // validated before the credential is inspected, so this usage
                // error must not leave a half-built record directory behind.
                drop(_run_lock);
                let _ = fs::remove_dir_all(&run_dir);
                return Err(StageError::new(
                    Stage::AgentInput,
                    ErrorCode::RunConfigSchema,
                    format!(
                        "the model credential environment variable {:?} is not set",
                        config.model.api_key_env
                    ),
                ));
            }
            Box::new(DeepSeekClient::new(&config.model.base_url, key))
        }
    };

    let docker_environment = runner.environment();
    record.environment.docker_context = docker_environment.context.clone();
    record.environment.docker_server_version = docker_environment.server_version.clone();

    let spec = ContainerSpec::new(pinned_reference(
        &loaded.task.image.reference,
        &loaded.task.image.digest,
    ));
    let container = match runner.start(&spec) {
        Ok(container) => container,
        Err(failure) => {
            let error = docker::start_error(failure);
            return fail_before_container(
                request,
                &run_dir,
                record,
                error,
                EndReason::InputFailure,
                started_at,
                started,
            );
        }
    };
    record.environment.container_id = Some(container.0.clone());
    record.environment.image_id = Some(image.id.clone());
    record.environment.image_platform = Some(image.platform.clone());
    record.cleanup = CleanupFacts {
        attempted: true,
        container_removed: None,
        verified: false,
        message: None,
    };

    if let Err(error) = prepare_execution(runner, &container, &loaded, &run_dir) {
        let cleanup = cleanup_container(runner, &container);
        record.cleanup = cleanup;
        if !record.cleanup.verified {
            record
                .warnings
                .push("container cleanup could not be verified".to_string());
        }
        record.warnings.push(error.message.clone());
        record.end_reason = EndReason::ToolEnvironmentFailure;
        record.error = Some(RunError {
            stage: error.stage,
            code: error.code,
            message: error.message,
        });
        record.timing = timing(created_at.clone(), started_at, started);
        return finish_record(&run_dir, record);
    }
    let baseline_sha = match grading::checkout_baseline(runner, &container, &loaded.task) {
        Ok(sha) => sha,
        Err(error) => {
            let cleanup = cleanup_container(runner, &container);
            record.cleanup = cleanup;
            if !record.cleanup.verified {
                record
                    .warnings
                    .push("container cleanup could not be verified".to_string());
            }
            record.warnings.push(error.message.clone());
            record.end_reason = EndReason::ToolEnvironmentFailure;
            record.error = Some(RunError {
                stage: error.stage,
                code: error.code,
                message: error.message,
            });
            record.timing = timing(created_at, started_at, started);
            return finish_record(&run_dir, record);
        }
    };
    record.environment.baseline_sha = Some(baseline_sha.clone());
    record.config = config.clone();

    let deadline = Instant::now() + Duration::from_secs(config.limits.wall_clock_seconds);
    let mut executor = ContainerToolExecutor::new(runner, container.clone(), config.clone());
    let outcome = run_agent(
        client.as_mut(),
        &mut executor,
        &config,
        messages,
        AgentLimits {
            deadline,
            max_requests: config.limits.max_model_requests,
            max_retries: config.limits.max_model_retries,
            request_timeout: Duration::from_secs(config.limits.request_timeout_seconds),
        },
    );

    let mut submission = Submission::none(AbsentReason::NoCommit);
    for tool in &outcome.tools {
        if tool.name == "commit" && tool.ok {
            if let Some(sha) = &tool.commit_sha {
                submission.commits.push(CommitRecord {
                    tool_seq: tool.seq,
                    sha: sha.clone(),
                });
            }
        }
    }
    let mut end_reason = outcome.end_reason;
    let mut error = outcome.error.clone();
    let mut warnings = outcome.warnings.clone();
    let mut exhausted = outcome.exhausted;
    let mut candidate_path = None;

    let unconfirmed = outcome.tools.iter().any(|tool| {
        tool.name == "commit"
            && tool.error_code == Some(run_record::ToolErrorCode::CommitUnconfirmed)
    });
    if unconfirmed {
        // The confirmed history stays factual; only the candidate pointer is
        // unknown because HEAD could not be read.
        submission.commit = None;
        submission.absent_reason = Some(AbsentReason::CommitUnconfirmed);
        end_reason = EndReason::InternalError;
        error = Some(RunError {
            stage: Stage::Internal,
            code: Some(ErrorCode::CommitUnconfirmed),
            message: "commit-unconfirmed".to_string(),
        });
        exhausted = None;
        warnings.push("HEAD may have advanced; the workspace must not be reused".to_string());
    } else if let Some(last) = submission.commits.last() {
        submission.commit = Some(last.sha.clone());
        submission.absent_reason = None;
        match extract_candidate(runner, &container, &loaded.task, &last.sha) {
            Ok(patch) if patch.is_empty() => {
                submission.commit = None;
                submission.absent_reason = Some(AbsentReason::EmptyDiff);
                if end_reason == EndReason::Submitted {
                    end_reason = EndReason::EndedWithoutCandidate;
                }
            }
            Ok(patch) => {
                let path = run_dir.join("candidate.patch");
                match run_record::write_artifact(&run_dir, "candidate.patch", &patch) {
                    Ok(()) => {
                        record.candidate = Some(CandidateRecord {
                            commit: last.sha.clone(),
                            path: "candidate.patch".to_string(),
                            sha256: digest::sha256_digest(&patch),
                            bytes: patch.len() as u64,
                        });
                        record.artifacts.candidate = Some("candidate.patch".to_string());
                        candidate_path = Some(path);
                    }
                    Err(write_error) => {
                        // The container is still running: keep going so the
                        // cleanup and the record are still produced.
                        submission.commit = None;
                        submission.absent_reason = Some(AbsentReason::NoCommit);
                        note_candidate_failure(
                            &mut end_reason,
                            &mut error,
                            &mut exhausted,
                            &mut warnings,
                            &outcome.tools,
                            format!(
                                "candidate patch could not be written: {}",
                                write_error.message
                            ),
                        );
                    }
                }
            }
            Err(failure) => {
                submission.commit = None;
                submission.absent_reason = Some(AbsentReason::NoCommit);
                note_candidate_failure(
                    &mut end_reason,
                    &mut error,
                    &mut exhausted,
                    &mut warnings,
                    &outcome.tools,
                    format!("candidate patch could not be extracted: {failure:?}"),
                );
            }
        }
    } else if end_reason == EndReason::Submitted {
        end_reason = EndReason::EndedWithoutCandidate;
    }

    if let Ok(status) = runner.exec(
        &container,
        &[
            "git".to_string(),
            "-C".to_string(),
            loaded.task.grading.worktree.clone(),
            "status".to_string(),
            "--porcelain".to_string(),
        ],
        CLEANUP_TIMEOUT,
    ) {
        if !status.stdout.trim().is_empty() {
            warnings.push("uncommitted changes remain in the execution workspace".to_string());
        }
    }

    let cleanup = cleanup_container(runner, &container);
    record.cleanup = cleanup;
    if !record.cleanup.verified {
        warnings.push("container cleanup could not be verified".to_string());
    }

    record.requests = outcome.requests;
    record.tools = outcome.tools;
    record.usage = Usage {
        requests_used: record.requests.len() as u64,
        wall_clock_ms: outcome.wall_clock_ms,
        exhausted,
    };
    record.submission = submission;
    record.end_reason = end_reason;
    record.error = error;

    let mut fatal_record_write = false;
    if let Some(path) = candidate_path {
        let grade_request = GradeRequest {
            task_file: request.task_file.clone(),
            candidate: CandidateInput::Patch(path),
            records_dir: request.records_dir.clone(),
            timeout_seconds: None,
        };
        match grading::grade_with_loaded(&grade_request, &loaded, runner) {
            Ok(outcome) => {
                record.grading = Some(grading_binding(&outcome));
                record.artifacts.grading_record_dir =
                    Some(outcome.record_dir.to_string_lossy().into_owned());
            }
            Err(error) => {
                record.grading = Some(GradingBinding {
                    record_id: None,
                    record_dir: None,
                    attempted: true,
                    outcome: GradingOutcome::Error,
                    stage: Some(Stage::Internal),
                    regradable: false,
                    regradable_reason: Some(run_record::RegradableReason::RecordMissing),
                    checks: Vec::new(),
                });
                warnings.push(format!(
                    "grading record could not be written: {}",
                    error.message
                ));
                fatal_record_write = true;
            }
        }
    }
    record.warnings = warnings;
    record.timing = timing(created_at, started_at, started);

    let mut outcome = finish_record(&run_dir, record)?;
    outcome.exit_code = if fatal_record_write {
        70
    } else {
        outcome.record.exit_code()
    };
    Ok(outcome)
}

/// Records a candidate-freeze failure without discarding a stronger terminal
/// classification: an interrupted tool pins the end reason (invariant 18), so
/// overriding it here would make the whole record unverifiable.
fn note_candidate_failure(
    end_reason: &mut EndReason,
    error: &mut Option<RunError>,
    exhausted: &mut Option<Exhausted>,
    warnings: &mut Vec<String>,
    tools: &[ToolRecord],
    message: String,
) {
    let interrupted_budget = tools
        .iter()
        .any(|tool| tool.interrupted == Some(ToolInterrupt::BudgetTimeout));
    let terminal = matches!(
        end_reason,
        EndReason::InternalError | EndReason::ToolEnvironmentFailure | EndReason::ModelServiceError
    ) || (*end_reason == EndReason::BudgetExhausted && interrupted_budget);
    if terminal {
        warnings.push(message);
        return;
    }
    *end_reason = EndReason::InternalError;
    if let Some(marker) = exhausted.take() {
        let name = match marker {
            Exhausted::WallClock => "wall-clock",
            Exhausted::Requests => "model request",
        };
        warnings.push(format!(
            "the {name} budget was exhausted before the candidate was frozen"
        ));
    }
    warnings.push(message.clone());
    *error = Some(RunError {
        stage: Stage::Internal,
        code: Some(ErrorCode::Internal),
        message,
    });
}

fn fail_before_container(
    _request: &RunRequest,
    run_dir: &Path,
    mut record: RunRecord,
    error: StageError,
    end_reason: EndReason,
    started_at: SystemTime,
    started: Instant,
) -> Result<RunOutcome> {
    record.end_reason = end_reason;
    record.error = Some(RunError {
        stage: error.stage,
        code: error.code,
        message: error.message.clone(),
    });
    record.warnings.push(error.message);
    if !record.cleanup.attempted {
        record
            .warnings
            .push("container was never started".to_string());
    }
    record.timing = timing(record.created_at.clone(), started_at, started);
    let mut outcome = finish_record(run_dir, record)?;
    outcome.exit_code = 2;
    Ok(outcome)
}

fn lock_conflict_outcome(
    request: &RunRequest,
    config: ResolvedConfig,
    error: &StageError,
    started_at: SystemTime,
    started: Instant,
) -> Result<RunOutcome> {
    let run_id = ids::new_record_id(UNKNOWN_TASK)?;
    let run_dir = request.records_dir.join(&run_id);
    let created_at = ids::format_utc(started_at);
    let mut record = RunRecord::new(&run_id, created_at.clone(), config);
    record.artifacts = Artifacts::at(run_dir.to_string_lossy().into_owned());
    record.end_reason = EndReason::InputFailure;
    record.error = Some(RunError {
        stage: Stage::Internal,
        code: Some(ErrorCode::RecordLockConflict),
        message: error.message.clone(),
    });
    record
        .warnings
        .push("the run root was locked; no container was started".to_string());
    record.timing = timing(created_at, started_at, started);
    let mut outcome = finish_record(&run_dir, record)?;
    outcome.exit_code = 2;
    Ok(outcome)
}

fn finish_record(dir: &Path, record: RunRecord) -> Result<RunOutcome> {
    // `artifacts.config` is a fixed pointer, so every written record must come
    // with the resolved configuration next to it — including the records that
    // end before the task is parsed.
    let config_json = serde_json::to_vec_pretty(&record.config).map_err(|error| {
        StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("cannot serialize config.json: {error}"),
        )
    })?;
    run_record::write_artifact(dir, "config.json", &config_json)?;
    if let Err(violation) = record.validate() {
        return Err(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("run record is invalid: {violation}"),
        ));
    }
    run_record::write_record(dir, &record)?;
    let exit_code = record.exit_code();
    Ok(RunOutcome {
        record,
        record_dir: dir.to_path_buf(),
        exit_code,
    })
}

fn timing(created_at: String, _started_at: SystemTime, started: Instant) -> RunTiming {
    let finished_at = SystemTime::now();
    RunTiming {
        started_at: created_at,
        finished_at: ids::format_utc(finished_at),
        duration_ms: started.elapsed().as_millis() as u64,
    }
}

fn write_task_artifacts(dir: &Path, loaded: &LoadedTask, config: &ResolvedConfig) -> Result<()> {
    run_record::write_artifact(dir, "task.json", &loaded.raw_bytes)?;
    let mut value: Value = serde_json::from_slice(&loaded.raw_bytes).map_err(|error| {
        StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("task bytes cannot be re-read as JSON: {error}"),
        )
    })?;
    value["problemStatement"] = Value::String(
        loaded
            .paths
            .problem_statement
            .to_string_lossy()
            .into_owned(),
    );
    value["baseline"]["repository"] =
        Value::String(loaded.paths.repository.to_string_lossy().into_owned());
    value["grading"]["materialsDir"] =
        Value::String(loaded.paths.materials_dir.to_string_lossy().into_owned());
    let anchored = serde_json::to_vec_pretty(&value).map_err(|error| {
        StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("cannot serialize task.anchored.json: {error}"),
        )
    })?;
    run_record::write_artifact(dir, "task.anchored.json", &anchored)?;
    let config_json = serde_json::to_vec_pretty(config).map_err(|error| {
        StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("cannot serialize config.json: {error}"),
        )
    })?;
    run_record::write_artifact(dir, "config.json", &config_json)
}

fn verify_task(loaded: &LoadedTask) -> Result<()> {
    loaded.task.verify_anchors(&loaded.paths.task_file)?;
    loaded.task.verify_files(&loaded.paths.task_file)?;
    crate::gitrepo::verify_baseline(&loaded.paths.repository, &loaded.task.baseline.commit)
}

/// Reads the problem statement before any container exists.
///
/// The anchor check only proves the file is there; a statement that cannot be
/// decoded must still end as a task-input failure with a written record rather
/// than as an unrecorded error after the container has started.
fn read_problem_statement(loaded: &LoadedTask) -> Result<Vec<Value>> {
    let problem = fs::read_to_string(&loaded.paths.problem_statement).map_err(|error| {
        StageError::new(
            Stage::TaskInput,
            ErrorCode::AnchorInvalid,
            format!(
                "cannot read problem statement {}: {error}",
                loaded.paths.problem_statement.display()
            ),
        )
    })?;
    Ok(initial_messages(&loaded.task, &problem))
}

fn preflight_image(
    runner: &dyn ContainerRunner,
    task: &TaskRecord,
) -> Result<docker::ImageInspect> {
    let image = runner
        .inspect_image(&task.image.reference)
        .map_err(|failure| {
            StageError::new(
                Stage::Environment,
                ErrorCode::ImageUnavailable,
                format!(
                    "local image {} is unavailable: {failure:?}",
                    task.image.reference
                ),
            )
        })?;
    if !grading::image_carries_digest(&image, &task.image.digest) {
        return Err(StageError::new(
            Stage::Environment,
            ErrorCode::ImageUnavailable,
            format!(
                "local image {} does not carry {}",
                task.image.reference, task.image.digest
            ),
        ));
    }
    image.verify_platform()?;
    Ok(image)
}

fn prepare_execution(
    runner: &dyn ContainerRunner,
    container: &ContainerId,
    loaded: &LoadedTask,
    run_dir: &Path,
) -> Result<()> {
    docker::wait_ready(
        runner,
        container,
        docker::timeout_for(TimeoutPhase::Readiness),
    )?;
    let dependencies = vec![
        "sh".to_string(),
        "-c".to_string(),
        "for c in setsid sleep sed cut mkdir sha256sum realpath cat head dirname rm git python3; \
         do command -v \"$c\" >/dev/null 2>&1 || exit 7; done"
            .to_string(),
    ];
    match runner.exec(
        container,
        &dependencies,
        docker::timeout_for(TimeoutPhase::Readiness),
    ) {
        Ok(output) if output.status == 0 => {}
        Ok(output) => {
            return Err(StageError::new(
                Stage::Environment,
                ErrorCode::ContainerStartFailed,
                format!("wrapper dependencies are missing (exit {})", output.status),
            ))
        }
        Err(failure) => {
            return Err(StageError::new(
                Stage::Environment,
                ErrorCode::ContainerStartFailed,
                format!("wrapper dependency probe failed: {failure:?}"),
            ))
        }
    }
    let staging = run_dir.join(STAGING_DIR);
    fs::create_dir_all(&staging).map_err(|error| {
        StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("cannot create {}: {error}", staging.display()),
        )
    })?;
    let bundle = staging.join("baseline.bundle");
    crate::gitrepo::create_bundle(&loaded.paths.repository, &bundle)?;
    runner
        .copy_in(
            container,
            &bundle,
            &format!("{}/baseline.bundle", docker::INPUTS_ROOT),
        )
        .map_err(docker::copy_error)?;
    docker::seal_materials(runner, container)?;
    docker::verify_materials_readonly(runner, container)?;
    let _ = fs::remove_dir_all(&staging);
    Ok(())
}

fn extract_candidate(
    runner: &dyn ContainerRunner,
    container: &ContainerId,
    task: &TaskRecord,
    commit: &str,
) -> std::result::Result<Vec<u8>, docker::CommandFailure> {
    let command = vec![
        "git".to_string(),
        "-C".to_string(),
        task.grading.worktree.clone(),
        "diff".to_string(),
        "--full-index".to_string(),
        "--binary".to_string(),
        task.baseline.commit.clone(),
        commit.to_string(),
    ];
    match runner.exec(container, &command, CLEANUP_TIMEOUT) {
        Ok(output) if output.status == 0 => Ok(output.stdout.into_bytes()),
        Ok(output) => Err(docker::CommandFailure::Failed {
            status: Some(output.status),
            stderr: output.stderr,
        }),
        Err(failure) => Err(failure),
    }
}

fn cleanup_container(runner: &dyn ContainerRunner, container: &ContainerId) -> CleanupFacts {
    let removed = runner.remove(container);
    match removed {
        Ok(()) => match runner.container_exists(container) {
            Ok(false) => CleanupFacts {
                attempted: true,
                container_removed: Some(true),
                verified: true,
                message: None,
            },
            Ok(true) => CleanupFacts {
                attempted: true,
                container_removed: Some(false),
                verified: false,
                message: Some("the container still exists after removal".to_string()),
            },
            Err(failure) => CleanupFacts {
                attempted: true,
                container_removed: None,
                verified: false,
                message: Some(format!("cannot verify removal: {failure:?}")),
            },
        },
        Err(failure) => CleanupFacts {
            attempted: true,
            container_removed: Some(false),
            verified: false,
            message: Some(format!("removal failed: {failure:?}")),
        },
    }
}

fn grading_binding(outcome: &GradeOutcome) -> GradingBinding {
    let record = &outcome.record;
    let (regradable, regradable_reason) = run_record::evaluate_regradable(&outcome.record_dir);
    GradingBinding {
        record_id: Some(record.record_id.clone()),
        record_dir: Some(outcome.record_dir.to_string_lossy().into_owned()),
        attempted: true,
        outcome: match record.outcome {
            crate::record::Outcome::Passed => GradingOutcome::Passed,
            crate::record::Outcome::Failed => GradingOutcome::Failed,
            crate::record::Outcome::Error => GradingOutcome::Error,
        },
        stage: record.stage,
        regradable,
        regradable_reason,
        checks: record
            .checks
            .iter()
            .map(|check| RunCheck {
                id: check.id.clone(),
                executed: check.executed,
                status: check.status,
            })
            .collect(),
    }
}

fn pinned_reference(reference: &str, digest: &str) -> String {
    if reference.contains('@') {
        reference.to_string()
    } else {
        format!("{reference}@{digest}")
    }
}

/// Human-readable summary for the CLI.
pub fn render_summary(outcome: &RunOutcome) -> String {
    use std::fmt::Write as _;
    let record = &outcome.record;
    let mut out = String::new();
    let _ = writeln!(out, "run: {}", outcome.record_dir.display());
    if let Some(task) = &record.task {
        let _ = writeln!(out, "task: {} {}", task.task_id, task.task_version);
        let _ = writeln!(
            out,
            "baseline: {} (checked out {})",
            task.baseline_commit,
            record.environment.baseline_sha.as_deref().unwrap_or("none")
        );
    } else {
        let _ = writeln!(out, "task: unknown");
    }
    let turns = record
        .requests
        .iter()
        .map(|request| request.turn)
        .max()
        .unwrap_or(0);
    let _ = writeln!(
        out,
        "model: {} (turns {}, attempts {}/{}, retries 0/{}, wall {:.1}s/{}s)",
        record.config.model.id,
        turns,
        record.usage.requests_used,
        record.config.limits.max_model_requests,
        record.config.limits.max_model_retries,
        record.usage.wall_clock_ms as f64 / 1000.0,
        record.config.limits.wall_clock_seconds
    );
    let _ = writeln!(
        out,
        "container: {} ({})",
        record
            .environment
            .container_id
            .as_deref()
            .unwrap_or("(none)"),
        if record.cleanup.verified {
            "removed, verified"
        } else if record.cleanup.attempted {
            "removal not verified"
        } else {
            "not created"
        }
    );
    match &record.candidate {
        Some(candidate) => {
            let _ = writeln!(
                out,
                "candidate: commit {} (patch {}, {} bytes)",
                candidate.commit, candidate.sha256, candidate.bytes
            );
        }
        None => {
            let _ = writeln!(out, "candidate: (none)");
        }
    }
    match &record.grading {
        Some(grading) => {
            let outcome = match grading.outcome {
                GradingOutcome::Passed => "passed",
                GradingOutcome::Failed => "failed",
                GradingOutcome::Error => "error",
            };
            let regradable = if grading.regradable {
                "regradable".to_string()
            } else {
                format!(
                    "not regradable: {}",
                    grading
                        .regradable_reason
                        .map(|reason| format!("{reason:?}"))
                        .unwrap_or_else(|| "unknown".to_string())
                )
            };
            let _ = writeln!(
                out,
                "grading: {} {} ({regradable})",
                grading.record_dir.as_deref().unwrap_or("(none)"),
                outcome
            );
            for check in &grading.checks {
                let status = match (check.executed, check.status) {
                    (true, Some(crate::record::CheckStatus::Pass)) => "pass",
                    (true, Some(crate::record::CheckStatus::Fail)) => "fail",
                    _ => "not-run",
                };
                let _ = writeln!(out, "  {:<18} {status}", check.id);
            }
        }
        None => {
            let _ = writeln!(out, "grading: (not run)");
        }
    }
    if let Some(error) = &record.error {
        let _ = writeln!(
            out,
            "error: {} {} {}",
            error.stage,
            error.code.map(|code| code.as_str()).unwrap_or("(none)"),
            error.message
        );
    }
    let _ = writeln!(out, "end: {}", record.end_reason.as_str());
    out
}
