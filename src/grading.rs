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
    TimeoutPhase, GRADING_ROOT, INPUTS_ROOT,
};
use crate::error::{ErrorCode, Result, Stage, StageError};
use crate::gitrepo;
use crate::ids;
use crate::patch;
use crate::record::{
    self, Artifacts, Candidate, CandidateKind, CheckResult, CheckStatus, Config, EnvironmentFacts,
    GradeRecord, Outcome, RecordError, RecordKind, TaskSnapshot, Timing,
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

/// Facts retained on a `regrade-input` record.
///
/// The task snapshot is only carried once `task.json` parsed successfully:
/// records with `task=null` must have empty `checks`. Every copied field is
/// sanitized so a corrupt parent record cannot produce an invalid new record:
/// the candidate must satisfy the approved Schema and the `taskSource` digest
/// must be a `sha256:` digest.
struct RegradeEvidence {
    parent_record_id: Option<String>,
    task_source: Option<record::TaskSource>,
    task: Option<TaskSnapshot>,
    snapshot_bytes: Option<Vec<u8>>,
    candidate: Option<Candidate>,
    checks: Vec<CheckResult>,
    timeout_seconds: Option<u64>,
}

impl RegradeEvidence {
    fn empty() -> Self {
        Self {
            parent_record_id: None,
            task_source: None,
            task: None,
            snapshot_bytes: None,
            candidate: None,
            checks: Vec::new(),
            timeout_seconds: None,
        }
    }

    fn from_parent(parent: &GradeRecord) -> Self {
        Self {
            parent_record_id: sanitize_parent_record_id(&parent.record_id),
            task_source: parent.task_source.clone().and_then(sanitize_task_source),
            task: None,
            snapshot_bytes: None,
            candidate: parent
                .candidate
                .clone()
                .filter(record::Candidate::is_schema_valid),
            checks: Vec::new(),
            timeout_seconds: None,
        }
    }

    fn with_snapshot(
        mut self,
        task: &TaskRecord,
        snapshot_bytes: Vec<u8>,
        timeout_seconds: u64,
    ) -> Self {
        self.task = Some(TaskSnapshot::from_task(task));
        self.snapshot_bytes = Some(snapshot_bytes);
        self.checks = unexecuted_checks(&task.expected_checks);
        self.timeout_seconds = Some(timeout_seconds);
        self
    }
}

/// Drops a recorded `taskSource` the Schema cannot carry.
fn sanitize_task_source(source: record::TaskSource) -> Option<record::TaskSource> {
    if !source.is_absolute() {
        return None;
    }
    Some(record::TaskSource {
        digest: source
            .digest
            .filter(|digest| crate::digest::is_digest(digest)),
        ..source
    })
}

fn regrade_error(code: ErrorCode, message: impl Into<String>) -> StageError {
    StageError::new(Stage::RegradeInput, code, message)
}

/// Keeps a parent record id only when the record Schema accepts it.
///
/// `parentRecordId` only has to be a non-empty string, exactly like the
/// original `recordId`, so any parent whose identity already passed the
/// record-id/leaf check is carried over verbatim. An empty original id yields
/// `None` instead of writing `""`; a regrade may only omit the parent while it
/// is a `regrade-input` record.
fn sanitize_parent_record_id(record_id: &str) -> Option<String> {
    (!record_id.is_empty()).then(|| record_id.to_string())
}

fn record_id_component(task: Option<&TaskSnapshot>) -> &str {
    task.map(|snapshot| snapshot.task_id.as_str())
        .filter(|id| {
            !id.is_empty() && *id != "." && *id != ".." && !id.contains('/') && !id.contains('\\')
        })
        .unwrap_or(UNKNOWN_TASK_ID)
}

/// Writes the `regrade-input`/`environment` record for a rejected regrade.
#[allow(clippy::too_many_arguments)]
fn fail_regrade(
    mut evidence: RegradeEvidence,
    error: StageError,
    records_dir: &Path,
    created_at: String,
    started_at: SystemTime,
    started: Instant,
) -> Result<GradeOutcome> {
    let task_id = record_id_component(evidence.task.as_ref()).to_string();
    let record_id = ids::new_record_id(&task_id)?;
    let dir = record::record_dir(records_dir, &record_id);
    let mut record = base_record(record_id, created_at);
    record.kind = RecordKind::Regrade;
    record.parent_record_id = evidence.parent_record_id.take();
    record.task_source = evidence.task_source.take();
    record.task = evidence.task.take();
    record.candidate = evidence.candidate.take();
    record.checks = std::mem::take(&mut evidence.checks);
    record.config = match evidence.timeout_seconds {
        Some(seconds) => Config::seconds(seconds),
        None => Config::unresolved(),
    };
    apply_failure(&mut record, &error);
    let files = match evidence.snapshot_bytes.take() {
        Some(bytes) => vec![PendingArtifact::evidence(TASK_SNAPSHOT_ARTIFACT, bytes)],
        None => Vec::new(),
    };
    complete(record, &dir, files, started_at, started)
}

/// Verifies the fixed inputs in contract order before a container exists.
fn map_regrade_preflight(error: StageError) -> StageError {
    // `anchor-invalid` is only defined for `task-input`; a regrade reports an
    // unusable baseline repository as an unresolved path.
    if error.stage == Stage::TaskInput && error.code != Some(ErrorCode::AnchorInvalid) {
        StageError {
            stage: Stage::RegradeInput,
            code: error.code,
            message: error.message,
        }
    } else {
        regrade_error(
            ErrorCode::PathUnresolved,
            format!("baseline repository cannot be verified: {}", error.message),
        )
    }
}

/// Maps the bundle-clone failure to the record kind: `grade` reports
/// `task-input`, `regrade` reports the equivalent `regrade-input` stage.
fn map_input_stage(kind: RecordKind, error: StageError) -> StageError {
    if kind == RecordKind::Regrade && error.stage == Stage::TaskInput {
        StageError {
            stage: Stage::RegradeInput,
            code: error.code,
            message: error.message,
        }
    } else {
        error
    }
}

/// `recordId` of the canonical `--record` path, used as `parentRecordId` when a
/// regrade cannot read its parent because the records directory is locked.
fn record_id_hint(record_dir: &Path) -> Option<String> {
    record_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty() && name != "." && name != "..")
        .filter(|name| ids::parse_record_id(name).is_some())
}

/// Writes the `internal`/`record-lock-conflict` record FR-021 requires when
/// another process holds the records-directory lock.
///
/// The record carries no score: `task`, `candidate` and `checks` are empty,
/// `config` is null and cleanup was not attempted. A regrade record needs a
/// non-empty `parentRecordId`; if the caller supplied no usable record path,
/// the conflict is recorded with `kind=grade` rather than dropping the record.
#[allow(clippy::too_many_arguments)]
fn lock_conflict_outcome(
    records_dir: &Path,
    mut kind: RecordKind,
    parent_record_id: Option<String>,
    error: &StageError,
    created_at: String,
    started_at: SystemTime,
    started: Instant,
) -> Result<GradeOutcome> {
    if kind == RecordKind::Regrade && parent_record_id.is_none() {
        kind = RecordKind::Grade;
    }
    let record_id = ids::new_record_id(UNKNOWN_TASK_ID)?;
    let dir = record::record_dir(records_dir, &record_id);
    let mut record = base_record(record_id, created_at);
    record.kind = kind;
    record.parent_record_id = parent_record_id;
    apply_failure(
        &mut record,
        &StageError::new(
            Stage::Internal,
            ErrorCode::RecordLockConflict,
            error.message.clone(),
        ),
    );
    complete(record, &dir, Vec::new(), started_at, started)
}

/// Regrades a saved record with operator-provided expectations.
///
/// Preconditions are checked in `data-model.md` §6 order with no container:
/// record identity, `taskSource`, the stored task snapshot, the candidate
/// snapshot, the operator expectations and finally the fixed inputs. Any
/// failure is a `regrade-input` error except an unavailable Docker daemon,
/// which is an `environment` error.
pub fn regrade(request: &RegradeRequest, runner: &dyn ContainerRunner) -> Result<GradeOutcome> {
    let started_at = SystemTime::now();
    let started = Instant::now();
    let created_at = ids::format_utc(started_at);
    let _lock = match record::lock_record_dir(&request.records_dir) {
        Ok(lock) => lock,
        Err(error) if error.code == Some(ErrorCode::RecordLockConflict) => {
            return lock_conflict_outcome(
                &request.records_dir,
                RecordKind::Regrade,
                record_id_hint(&request.record_dir),
                &error,
                created_at,
                started_at,
                started,
            );
        }
        Err(error) => return Err(error),
    };

    let parent = match record::read_record(&request.record_dir) {
        Ok(parent) => parent,
        Err(error) => {
            return fail_regrade(
                RegradeEvidence::empty(),
                error,
                &request.records_dir,
                created_at,
                started_at,
                started,
            );
        }
    };

    if parent.schema_version != 1 {
        return fail_regrade(
            RegradeEvidence::empty(),
            regrade_error(
                ErrorCode::RecordUnreadable,
                format!(
                    "record.json schemaVersion must be 1, found {}",
                    parent.schema_version
                ),
            ),
            &request.records_dir,
            created_at,
            started_at,
            started,
        );
    }

    let invalid_parent = match (&parent.kind, &parent.parent_record_id) {
        (RecordKind::Grade, Some(_)) => true,
        (RecordKind::Grade, None) => false,
        (RecordKind::Regrade, Some(parent_id)) => parent_id.is_empty(),
        (RecordKind::Regrade, None) => parent.stage != Some(Stage::RegradeInput),
    };
    if invalid_parent {
        return fail_regrade(
            RegradeEvidence::from_parent(&parent),
            regrade_error(
                ErrorCode::RecordUnreadable,
                "record has an invalid parentRecordId for its kind",
            ),
            &request.records_dir,
            created_at,
            started_at,
            started,
        );
    }

    if let Err(violation) = parent.verify_dir(&request.record_dir) {
        return fail_regrade(
            RegradeEvidence::from_parent(&parent),
            regrade_error(ErrorCode::RecordIdMismatch, violation.to_string()),
            &request.records_dir,
            created_at,
            started_at,
            started,
        );
    }

    let evidence = RegradeEvidence::from_parent(&parent);

    let source = match parent.task_source.clone() {
        Some(source) => source,
        None => {
            return fail_regrade(
                evidence,
                regrade_error(ErrorCode::TaskSourceMissing, "record has no taskSource"),
                &request.records_dir,
                created_at,
                started_at,
                started,
            );
        }
    };
    if !source.is_absolute() {
        return fail_regrade(
            evidence,
            regrade_error(
                ErrorCode::TaskSourceMissing,
                "taskSource.file and taskSource.baseDir must be absolute",
            ),
            &request.records_dir,
            created_at,
            started_at,
            started,
        );
    }
    let Some(source_digest) = source.digest.clone() else {
        return fail_regrade(
            evidence,
            regrade_error(
                ErrorCode::TaskSourceMissing,
                "taskSource.digest must be recorded to verify the task snapshot",
            ),
            &request.records_dir,
            created_at,
            started_at,
            started,
        );
    };
    let base_dir = PathBuf::from(&source.base_dir);
    if !base_dir.is_dir() {
        return fail_regrade(
            evidence,
            regrade_error(
                ErrorCode::PathUnresolved,
                format!(
                    "taskSource.baseDir {} is not an existing directory",
                    base_dir.display()
                ),
            ),
            &request.records_dir,
            created_at,
            started_at,
            started,
        );
    }

    let snapshot_path = request.record_dir.join(TASK_SNAPSHOT_ARTIFACT);
    let snapshot_bytes = match fs::read(&snapshot_path) {
        Ok(bytes) => bytes,
        Err(error) => {
            return fail_regrade(
                evidence,
                regrade_error(
                    ErrorCode::SnapshotMissing,
                    format!("cannot read {}: {error}", snapshot_path.display()),
                ),
                &request.records_dir,
                created_at,
                started_at,
                started,
            );
        }
    };
    let actual_snapshot_digest = digest::sha256_digest(&snapshot_bytes);
    if actual_snapshot_digest != source_digest {
        return fail_regrade(
            evidence,
            regrade_error(
                ErrorCode::SnapshotDigestMismatch,
                format!(
                    "task snapshot digest {actual_snapshot_digest} does not match {source_digest}"
                ),
            ),
            &request.records_dir,
            created_at,
            started_at,
            started,
        );
    }
    let parsed = match task::parse_task(&snapshot_bytes)
        .and_then(|task| task.validate_structure().map(|()| task))
    {
        Ok(task) => task,
        Err(error) => {
            return fail_regrade(
                evidence,
                regrade_error(
                    ErrorCode::SnapshotDigestMismatch,
                    format!(
                        "task snapshot does not describe a valid task: {}",
                        error.message
                    ),
                ),
                &request.records_dir,
                created_at,
                started_at,
                started,
            );
        }
    };

    let snapshot = TaskSnapshot::from_task(&parsed);
    let matches_parent = parent
        .task
        .as_ref()
        .is_some_and(|recorded| recorded.same_identity_as(&snapshot));
    if !matches_parent {
        return fail_regrade(
            evidence,
            regrade_error(
                ErrorCode::SnapshotMismatch,
                "task snapshot identity does not match record.task",
            ),
            &request.records_dir,
            created_at,
            started_at,
            started,
        );
    }

    let effective_timeout = request
        .timeout_seconds
        .unwrap_or(parsed.timeouts.grading_seconds);
    let evidence = evidence.with_snapshot(&parsed, snapshot_bytes.clone(), effective_timeout);

    let candidate = match parent.candidate.clone() {
        Some(candidate) => candidate,
        None => {
            return fail_regrade(
                evidence,
                regrade_error(
                    ErrorCode::CandidateMissing,
                    "record has no candidate snapshot to reuse",
                ),
                &request.records_dir,
                created_at,
                started_at,
                started,
            );
        }
    };
    let candidate_state = match candidate.kind {
        CandidateKind::Patch => {
            if !candidate.is_schema_valid() {
                return fail_regrade(
                    evidence,
                    regrade_error(
                        ErrorCode::CandidateMissing,
                        "patch candidate metadata is incomplete",
                    ),
                    &request.records_dir,
                    created_at,
                    started_at,
                    started,
                );
            }
            let artifact = parent
                .artifacts
                .patch
                .as_deref()
                .filter(|name| !name.is_empty());
            let Some(artifact) = artifact else {
                return fail_regrade(
                    evidence,
                    regrade_error(
                        ErrorCode::CandidateMissing,
                        "record has no candidate.patch artifact",
                    ),
                    &request.records_dir,
                    created_at,
                    started_at,
                    started,
                );
            };
            let path = request.record_dir.join(artifact);
            let bytes = match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    return fail_regrade(
                        evidence,
                        regrade_error(
                            ErrorCode::CandidateMissing,
                            format!("cannot read {}: {error}", path.display()),
                        ),
                        &request.records_dir,
                        created_at,
                        started_at,
                        started,
                    );
                }
            };
            if !candidate.matches_bytes(&bytes) {
                return fail_regrade(
                    evidence,
                    regrade_error(
                        ErrorCode::CandidateMismatch,
                        format!("candidate snapshot {artifact} does not match its size and sha256"),
                    ),
                    &request.records_dir,
                    created_at,
                    started_at,
                    started,
                );
            }
            CandidateState::Patch { path, bytes }
        }
        CandidateKind::Baseline => {
            if !candidate.is_baseline_without_patch()
                || parent.artifacts.patch.is_some()
                || request.record_dir.join(PATCH_ARTIFACT).exists()
            {
                return fail_regrade(
                    evidence,
                    regrade_error(
                        ErrorCode::CandidateMismatch,
                        "baseline candidates must not carry a patch snapshot",
                    ),
                    &request.records_dir,
                    created_at,
                    started_at,
                    started,
                );
            }
            CandidateState::Baseline
        }
    };

    for (expected, recorded, flag) in [
        (
            request.expect_baseline.as_str(),
            snapshot.baseline_commit.as_str(),
            "--expect-baseline",
        ),
        (
            request.expect_image.as_str(),
            snapshot.image_digest.as_str(),
            "--expect-image",
        ),
        (
            request.expect_tests.as_str(),
            snapshot.tests_digest.as_str(),
            "--expect-tests",
        ),
    ] {
        if expected != recorded {
            return fail_regrade(
                evidence,
                regrade_error(
                    ErrorCode::ExpectationMismatch,
                    format!("{flag} {expected} does not match the record's {recorded}"),
                ),
                &request.records_dir,
                created_at,
                started_at,
                started,
            );
        }
    }

    let repository = task::resolve_against(&base_dir, &parsed.baseline.repository);
    let materials_dir = task::resolve_against(&base_dir, &parsed.grading.materials_dir);

    if let Err(error) = gitrepo::verify_baseline(&repository, &parsed.baseline.commit) {
        return fail_regrade(
            evidence,
            map_regrade_preflight(error),
            &request.records_dir,
            created_at,
            started_at,
            started,
        );
    }

    let docker_environment = runner.environment();
    if docker_environment.server_version.is_none() {
        return fail_regrade(
            evidence,
            StageError::new(
                Stage::Environment,
                ErrorCode::DockerUnavailable,
                "the Docker daemon is unavailable",
            ),
            &request.records_dir,
            created_at,
            started_at,
            started,
        );
    }

    let image = match runner.inspect_image(&parsed.image.reference) {
        Ok(image) => image,
        Err(failure) => {
            return fail_regrade(
                evidence,
                regrade_error(
                    ErrorCode::ImageMissing,
                    format!(
                        "local image {} is unavailable: {failure:?}",
                        parsed.image.reference
                    ),
                ),
                &request.records_dir,
                created_at,
                started_at,
                started,
            );
        }
    };
    if !image_carries_digest(&image, &parsed.image.digest) {
        return fail_regrade(
            evidence,
            regrade_error(
                ErrorCode::ImageMissing,
                format!(
                    "local image {} does not carry {}",
                    parsed.image.reference, parsed.image.digest
                ),
            ),
            &request.records_dir,
            created_at,
            started_at,
            started,
        );
    }
    if image.platform != parsed.image.platform {
        return fail_regrade(
            evidence,
            regrade_error(
                ErrorCode::ImagePlatformMismatch,
                format!(
                    "local image platform {} does not match {}",
                    image.platform, parsed.image.platform
                ),
            ),
            &request.records_dir,
            created_at,
            started_at,
            started,
        );
    }

    let record_id = ids::new_record_id(&parsed.task_id)?;
    // Stage the materials and the verified candidate bytes before the record
    // is assembled, so a failure writes no candidate snapshot and the staged
    // digest is the one the container will receive.
    let staged = match stage_inputs(
        &record_id,
        RecordKind::Regrade,
        &materials_dir,
        &parsed.grading.tests_digest,
        &candidate_state,
    ) {
        Ok(staged) => staged,
        Err(error) => {
            return fail_regrade(
                evidence,
                error,
                &request.records_dir,
                created_at,
                started_at,
                started,
            );
        }
    };

    let record_dir = record::record_dir(&request.records_dir, &record_id);
    let mut record = base_record(record_id, created_at);
    record.kind = RecordKind::Regrade;
    record.parent_record_id = sanitize_parent_record_id(&parent.record_id);
    record.task_source = Some(source);
    record.task = Some(snapshot);
    record.candidate = Some(candidate);
    record.config = Config::seconds(effective_timeout);
    record.checks = unexecuted_checks(&parsed.expected_checks);

    let mut files = vec![PendingArtifact::evidence(
        TASK_SNAPSHOT_ARTIFACT,
        snapshot_bytes,
    )];
    if let CandidateState::Patch { bytes, .. } = &candidate_state {
        files.push(PendingArtifact::new(
            PATCH_ARTIFACT,
            ArtifactField::Patch,
            bytes.clone(),
        ));
        if let Err(error) = patch::check_patch_scope(bytes, &parsed.allowed_paths) {
            apply_failure(&mut record, &error);
            return complete(record, &record_dir, files, started_at, started);
        }
    }

    run_grading(
        record,
        &record_dir,
        files,
        GradingRun {
            task: &parsed,
            repository: &repository,
            staged,
            candidate: &candidate_state,
            image,
            timeout_override: request.timeout_seconds,
        },
        started_at,
        started,
        runner,
    )
}

/// Runs one grade end to end.
///
/// Every exit path writes a record except the fatal record-write failure that
/// maps to exit code 70; a locked records directory is recorded as
/// `internal`/`record-lock-conflict` with an empty score.
pub fn grade(request: &GradeRequest, runner: &dyn ContainerRunner) -> Result<GradeOutcome> {
    let started_at = SystemTime::now();
    let started = Instant::now();
    let created_at = ids::format_utc(started_at);
    let _lock = match record::lock_record_dir(&request.records_dir) {
        Ok(lock) => lock,
        Err(error) if error.code == Some(ErrorCode::RecordLockConflict) => {
            return lock_conflict_outcome(
                &request.records_dir,
                RecordKind::Grade,
                None,
                &error,
                created_at,
                started_at,
                started,
            );
        }
        Err(error) => return Err(error),
    };

    let bytes = match task::read_task_file(&request.task_file) {
        Ok(bytes) => bytes,
        Err(error) => {
            let record_id = ids::new_record_id(UNKNOWN_TASK_ID)?;
            let dir = record::record_dir(&request.records_dir, &record_id);
            let mut record = base_record(record_id, created_at.clone());
            apply_failure(&mut record, &error);
            return complete(record, &dir, Vec::new(), started_at, started);
        }
    };
    let loaded = match task::load_task_bytes(&request.task_file, &bytes) {
        Ok(loaded) => loaded,
        Err(error) => {
            // The snapshot and the anchor describe the bytes that failed to
            // parse; the file is not read a second time.
            let record_id = ids::new_record_id(UNKNOWN_TASK_ID)?;
            let dir = record::record_dir(&request.records_dir, &record_id);
            let mut record = base_record(record_id, created_at.clone());
            record.task_source = task::task_source_from_bytes(&request.task_file, &bytes).ok();
            let files = vec![PendingArtifact::evidence(TASK_SNAPSHOT_ARTIFACT, bytes)];
            apply_failure(&mut record, &error);
            return complete(record, &dir, files, started_at, started);
        }
    };

    grade_loaded_locked(request, &loaded, runner, created_at, started_at, started)
}

#[allow(clippy::too_many_arguments)]
fn grade_loaded_locked(
    request: &GradeRequest,
    loaded: &task::LoadedTask,
    runner: &dyn ContainerRunner,
    created_at: String,
    started_at: SystemTime,
    started: Instant,
) -> Result<GradeOutcome> {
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

    let mut files = vec![PendingArtifact::evidence(
        TASK_SNAPSHOT_ARTIFACT,
        loaded.raw_bytes.clone(),
    )];

    if let Err(error) = task.verify_anchors(&request.task_file) {
        apply_failure(&mut record, &error);
        return complete(record, &record_dir, files, started_at, started);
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

    if let Err(error) = gitrepo::verify_baseline(&loaded.paths.repository, &task.baseline.commit) {
        apply_failure(&mut record, &error);
        return complete(record, &record_dir, files, started_at, started);
    }

    // Stage the verified bytes before any container exists: the digest is
    // computed on the staged materials and the container copies the staged
    // candidate patch and materials, never the user paths.
    let staged = match stage_inputs(
        &record.record_id,
        RecordKind::Grade,
        &loaded.paths.materials_dir,
        &task.grading.tests_digest,
        &candidate_state,
    ) {
        Ok(staged) => staged,
        Err(error) => {
            apply_failure(&mut record, &error);
            return complete(record, &record_dir, files, started_at, started);
        }
    };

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

    run_grading(
        record,
        &record_dir,
        files,
        GradingRun {
            task: &task,
            repository: &loaded.paths.repository,
            staged,
            candidate: &candidate_state,
            image,
            timeout_override: request.timeout_seconds,
        },
        started_at,
        started,
        runner,
    )
}

/// Grades bytes that were already read, parsed and validated.
///
/// The run orchestrator passes the `LoadedTask` captured at startup so the
/// original task file is never read again during grading.
pub(crate) fn grade_with_loaded(
    request: &GradeRequest,
    loaded: &task::LoadedTask,
    runner: &dyn ContainerRunner,
) -> Result<GradeOutcome> {
    let started_at = SystemTime::now();
    let started = Instant::now();
    let created_at = ids::format_utc(started_at);
    let _lock = match record::lock_record_dir(&request.records_dir) {
        Ok(lock) => lock,
        Err(error) if error.code == Some(ErrorCode::RecordLockConflict) => {
            return lock_conflict_outcome(
                &request.records_dir,
                RecordKind::Grade,
                None,
                &error,
                created_at,
                started_at,
                started,
            );
        }
        Err(error) => return Err(error),
    };
    grade_loaded_locked(request, loaded, runner, created_at, started_at, started)
}

struct GradingRun<'a> {
    task: &'a TaskRecord,
    repository: &'a Path,
    staged: StagedInputs,
    candidate: &'a CandidateState,
    image: docker::ImageInspect,
    timeout_override: Option<u64>,
}

#[allow(clippy::too_many_arguments)]
fn run_grading(
    mut record: GradeRecord,
    record_dir: &Path,
    mut files: Vec<PendingArtifact>,
    run: GradingRun<'_>,
    started_at: SystemTime,
    started: Instant,
    runner: &dyn ContainerRunner,
) -> Result<GradeOutcome> {
    let GradingRun {
        task,
        repository,
        staged,
        candidate,
        image,
        timeout_override,
    } = run;

    // Host-side transport first: bundle creation, the host clone check and the
    // applied-patch scope check run before any container exists, so an
    // unreachable baseline or an out-of-scope patch is an early verdict
    // without Docker or container facts.
    let bundle = staged.staging.path().join("baseline.bundle");
    if let Err(error) = gitrepo::create_bundle(repository, &bundle) {
        apply_failure(&mut record, &error);
        return complete(record, record_dir, files, started_at, started);
    }
    let host_clone = staged.staging.path().join("bundle-clone");
    if let Err(error) = gitrepo::verify_bundle_clone(&bundle, &host_clone, &task.baseline.commit) {
        let error = map_input_stage(record.kind, error);
        apply_failure(&mut record, &error);
        return complete(record, record_dir, files, started_at, started);
    }

    // Decide the applied patch scope on the host, before a container exists.
    // An out-of-scope working tree is then a truthful `patch-scope` record.
    if let Some(patch) = &staged.candidate_patch {
        match host_applied_patch_scope(&host_clone, patch, &task.allowed_paths) {
            Ok(None) => {}
            Ok(Some(error)) | Err(error) => {
                apply_failure(&mut record, &error);
                return complete(record, record_dir, files, started_at, started);
            }
        }
    }

    record.environment.image_id = Some(image.id);
    record.environment.image_platform = Some(image.platform);
    let docker_environment = runner.environment();
    record.environment.docker_context = docker_environment.context;
    record.environment.docker_server_version = docker_environment.server_version;

    let spec = ContainerSpec::new(pinned_reference(&task.image.reference, &task.image.digest));
    let container = match runner.start(&spec) {
        Ok(container) => container,
        Err(failure) => {
            apply_failure(&mut record, &docker::start_error(failure));
            return complete(record, record_dir, files, started_at, started);
        }
    };
    record.environment.container_id = Some(container.0.clone());

    if let Err(error) = docker::wait_ready(
        runner,
        &container,
        docker::timeout_for(TimeoutPhase::Readiness),
    ) {
        return fail_container(
            record, record_dir, files, started_at, started, runner, &container, error,
        );
    }

    if let Err(error) = copy_inputs(
        runner,
        &container,
        &staged.materials,
        &bundle,
        staged.candidate_patch.as_deref(),
    ) {
        return fail_container(
            record, record_dir, files, started_at, started, runner, &container, error,
        );
    }

    if let Err(error) = docker::seal_materials(runner, &container) {
        return fail_container(
            record, record_dir, files, started_at, started, runner, &container, error,
        );
    }

    if let Err(error) = docker::verify_materials_readonly(runner, &container) {
        return fail_container(
            record, record_dir, files, started_at, started, runner, &container, error,
        );
    }

    match checkout_baseline(runner, &container, task) {
        Ok(resolved) => record.environment.baseline_sha = Some(resolved),
        Err(error) => {
            return fail_container(
                record, record_dir, files, started_at, started, runner, &container, error,
            )
        }
    }

    if matches!(candidate, CandidateState::Patch { .. }) {
        if let Err(error) = apply_patch(runner, &container, task) {
            return fail_container(
                record, record_dir, files, started_at, started, runner, &container, error,
            );
        }
        // Defense in depth. The host check already decided the applied scope,
        // so an out-of-scope path here contradicts it and is an internal error
        // with the real container facts instead of a cleared `patch-scope`.
        if let Err(error) = verify_applied_patch_scope(runner, &container, task) {
            let error = if error.stage == Stage::PatchScope {
                StageError::new(
                    Stage::Internal,
                    ErrorCode::Internal,
                    format!(
                        "container worktree contradicts the host applied-scope check: {}",
                        error.message
                    ),
                )
            } else {
                error
            };
            return fail_container(
                record, record_dir, files, started_at, started, runner, &container, error,
            );
        }
    }

    let grading_timeout = docker::grading_timeout(task.timeouts.grading_seconds, timeout_override);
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
                record, record_dir, files, started_at, started, runner, &container, error,
            );
        }
        Err(failure) => {
            let error = StageError::new(
                Stage::GradingIncomplete,
                ErrorCode::EntrypointNonzero,
                format!("grading entrypoint could not run: {failure:?}"),
            );
            return fail_container(
                record, record_dir, files, started_at, started, runner, &container, error,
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
            record, record_dir, files, started_at, started, runner, &container, error,
        );
    }

    let results = match runner.read_file(&container, &task.grading.results_path) {
        Ok(bytes) => bytes,
        Err(failure) => {
            record.checks = Vec::new();
            let error = docker::result_read_error(failure);
            return fail_container(
                record, record_dir, files, started_at, started, runner, &container, error,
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
            record, record_dir, files, started_at, started, runner, &container, error,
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
            record, record_dir, files, started_at, started, runner, &container, error,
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
    complete(record, record_dir, files, started_at, started)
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

/// Copies the baseline bundle, the staged candidate patch and the staged
/// grading materials into the container.
///
/// Every host path is a staged copy whose bytes or digest were verified
/// before the container existed; the original user paths are never copied.
fn copy_inputs(
    runner: &dyn ContainerRunner,
    container: &ContainerId,
    materials_dir: &Path,
    bundle: &Path,
    candidate_patch: Option<&Path>,
) -> Result<()> {
    runner
        .copy_in(container, bundle, &format!("{INPUTS_ROOT}/baseline.bundle"))
        .map_err(docker::copy_error)?;
    if let Some(patch) = candidate_patch {
        runner
            .copy_in(container, patch, &format!("{INPUTS_ROOT}/candidate.patch"))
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

pub(crate) fn checkout_baseline(
    runner: &dyn ContainerRunner,
    container: &ContainerId,
    task: &TaskRecord,
) -> Result<String> {
    let worktree = task.grading.worktree.as_str();
    let commit = task.baseline.commit.as_str();
    let timeout = docker::timeout_for(TimeoutPhase::Copy);
    let steps: [Vec<String>; 3] = [
        vec![
            "git".to_string(),
            "clone".to_string(),
            "-q".to_string(),
            format!("{INPUTS_ROOT}/baseline.bundle"),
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
    Ok(resolved.to_string())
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
        format!("{INPUTS_ROOT}/candidate.patch"),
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

/// Defense-in-depth scope check inside the container after `git apply`.
///
/// The authoritative decision is [`host_applied_patch_scope`], which runs
/// before the container exists. This guard asks the container's working tree
/// for the paths that actually changed, including untracked and ignored new
/// files. A mismatch against the host verdict is reported by the caller as
/// `internal`; a probe failure is also `internal`.
fn verify_applied_patch_scope(
    runner: &dyn ContainerRunner,
    container: &ContainerId,
    task: &TaskRecord,
) -> Result<()> {
    let command = vec![
        "git".to_string(),
        "-C".to_string(),
        task.grading.worktree.clone(),
        "status".to_string(),
        "--porcelain=v1".to_string(),
        "-z".to_string(),
        "--untracked-files=all".to_string(),
        "--ignored=matching".to_string(),
    ];
    let output = runner
        .exec(container, &command, docker::timeout_for(TimeoutPhase::Copy))
        .map_err(|failure| {
            StageError::new(
                Stage::Internal,
                ErrorCode::Internal,
                format!("cannot read the applied patch scope: {failure:?}"),
            )
        })?;
    if output.status != 0 {
        return Err(StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!(
                "git status exited {}: {}",
                output.status,
                output.stderr.trim()
            ),
        ));
    }
    patch::validate_scope(&parse_status_paths(&output.stdout), &task.allowed_paths)
}

/// Applies the staged candidate patch to the host clone and validates the
/// paths Git actually changed.
///
/// - `Ok(None)` — the patch applied and every changed path is allowed, or the
///   patch does not apply on the host (that verdict stays with the container
///   so the record is still `patch-apply` / `patch-apply-failed`).
/// - `Ok(Some(error))` — the applied diff leaves `allowedPaths`, recorded as
///   `patch-scope` / `path-not-allowed` before a container exists.
/// - `Err(error)` — Git could not report the applied scope (`internal`).
fn host_applied_patch_scope(
    clone: &Path,
    patch: &Path,
    allowed: &[String],
) -> Result<Option<StageError>> {
    if !gitrepo::apply_patch(clone, patch)? {
        return Ok(None);
    }
    let status = gitrepo::status_paths(clone)?;
    match patch::validate_scope(&parse_status_paths(&status), allowed) {
        Ok(()) => Ok(None),
        Err(error) => Ok(Some(error)),
    }
}

/// Extracts changed paths from `git status --porcelain=v1 -z` output.
///
/// Each entry is `XY <path>`; a rename or copy is followed by its original
/// path in the next NUL-separated field, which is changed as well.
fn parse_status_paths(output: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut fields = output.split('\0');
    while let Some(field) = fields.next() {
        if field.len() < 4 {
            continue;
        }
        let status = &field[..2];
        paths.push(field[3..].to_string());
        if status.contains('R') || status.contains('C') {
            if let Some(original) = fields.next() {
                if !original.is_empty() {
                    paths.push(original.to_string());
                }
            }
        }
    }
    paths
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

/// Inputs copied into the container, staged before a container exists.
///
/// The digest of `materials` and the bytes of `candidate_patch` are exactly
/// what the container receives, so a concurrent edit of the user paths cannot
/// make the record, the verified digest and the executed inputs disagree.
struct StagedInputs {
    staging: StagingDir,
    materials: PathBuf,
    candidate_patch: Option<PathBuf>,
}

/// Stages the resolved grading materials and the verified candidate bytes.
///
/// A materials directory that cannot be staged is a missing input: `grade`
/// records `task-input` / `materials-missing`, while `regrade` keeps the
/// approved `regrade-input` / `tests-digest-mismatch` mapping because the
/// regrade code set has no `materials-missing`.
fn stage_inputs(
    record_id: &str,
    kind: RecordKind,
    materials_dir: &Path,
    tests_digest: &str,
    candidate: &CandidateState,
) -> Result<StagedInputs> {
    let staging = StagingDir::create(record_id)?;
    let missing_code = match kind {
        RecordKind::Grade => ErrorCode::MaterialsMissing,
        RecordKind::Regrade => ErrorCode::TestsDigestMismatch,
    };
    let materials = staging.path().join("materials");
    if let Err(message) = copy_materials(materials_dir, &materials) {
        return Err(staging_error(kind, missing_code, message));
    }
    let actual = digest::materials_digest(&materials).map_err(|error| {
        staging_error(
            kind,
            missing_code,
            format!("cannot verify staged grading materials: {}", error.message),
        )
    })?;
    if actual != tests_digest {
        return Err(staging_error(
            kind,
            ErrorCode::TestsDigestMismatch,
            format!("grading materials digest {actual} does not match {tests_digest}"),
        ));
    }
    let candidate_patch = match candidate {
        CandidateState::Baseline => None,
        CandidateState::Patch { bytes, .. } => {
            let path = staging.path().join("candidate.patch");
            fs::write(&path, bytes).map_err(|error| {
                StageError::new(
                    Stage::Internal,
                    ErrorCode::Internal,
                    format!("cannot stage the candidate patch: {error}"),
                )
            })?;
            Some(path)
        }
    };
    Ok(StagedInputs {
        staging,
        materials,
        candidate_patch,
    })
}

fn staging_error(kind: RecordKind, code: ErrorCode, message: String) -> StageError {
    let stage = match kind {
        RecordKind::Grade => Stage::TaskInput,
        RecordKind::Regrade => Stage::RegradeInput,
    };
    StageError::new(stage, code, message)
}

/// Recursively copies a grading materials directory.
///
/// Follows symlinks like [`digest::materials_digest`], so the staged tree has
/// the same file set and bytes as the tree that was digested.
fn copy_materials(from: &Path, to: &Path) -> std::result::Result<(), String> {
    if !from.is_dir() {
        return Err(format!("materials directory {} is missing", from.display()));
    }
    fs::create_dir_all(to)
        .map_err(|error| format!("cannot create staged materials {}: {error}", to.display()))?;
    let entries = fs::read_dir(from)
        .map_err(|error| format!("cannot read grading materials {}: {error}", from.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "cannot read grading materials entry in {}: {error}",
                from.display()
            )
        })?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        if source.is_dir() {
            copy_materials(&source, &target)?;
        } else {
            fs::copy(&source, &target).map_err(|error| {
                format!(
                    "cannot stage grading material {}: {error}",
                    source.display()
                )
            })?;
        }
    }
    Ok(())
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

enum ArtifactField {
    Patch,
    Results,
    Stdout,
    Stderr,
    Evidence,
}

impl ArtifactField {
    /// `true` when the record cannot be audited or regraded without the file.
    ///
    /// The task snapshot (`Evidence`) is required whenever the record names a
    /// parsed task, the patch snapshot whenever a patch candidate is graded and
    /// the results file whenever results were captured. Logs stay optional.
    fn is_required(&self, record: &GradeRecord) -> bool {
        match self {
            ArtifactField::Evidence => record.task.is_some(),
            ArtifactField::Patch | ArtifactField::Results => true,
            ArtifactField::Stdout | ArtifactField::Stderr => false,
        }
    }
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
        let required = artifact.field.is_required(&record);
        match fs::write(&path, &artifact.bytes) {
            Ok(()) => match artifact.field {
                ArtifactField::Patch => record.artifacts.patch = Some(artifact.name),
                ArtifactField::Results => record.artifacts.results = Some(artifact.name),
                ArtifactField::Stdout => record.artifacts.stdout = Some(artifact.name),
                ArtifactField::Stderr => record.artifacts.stderr = Some(artifact.name),
                ArtifactField::Evidence => {}
            },
            Err(error) if required => {
                return Err(StageError::new(
                    Stage::Internal,
                    ErrorCode::Internal,
                    format!(
                        "cannot write required grading artifact {}: {error}",
                        path.display()
                    ),
                ));
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn blocked_record_dir(artifact: &str) -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let dir = temp.path().join("record");
        fs::create_dir_all(dir.join(artifact)).expect("blocking directory");
        (temp, dir)
    }

    fn base_test_record() -> GradeRecord {
        base_record(
            "20260101T000000Z-shipping-threshold-abcdef".to_string(),
            "2026-01-01T00:00:00Z".to_string(),
        )
    }

    fn anchor_failure(record: &mut GradeRecord) {
        apply_failure(
            record,
            &StageError::new(Stage::TaskInput, ErrorCode::AnchorInvalid, "broken anchor"),
        );
    }

    #[test]
    fn required_task_snapshot_write_failure_is_fatal() {
        let (_temp, dir) = blocked_record_dir(TASK_SNAPSHOT_ARTIFACT);
        let mut record = base_test_record();
        record.task = Some(TaskSnapshot {
            task_id: "shipping-threshold".to_string(),
            task_version: "1.0.0".to_string(),
            baseline_commit: "0".repeat(40),
            image_reference: "rust:1.91.1".to_string(),
            image_digest: digest::sha256_digest(b"image"),
            image_platform: "linux/amd64".to_string(),
            tests_digest: digest::sha256_digest(b"tests"),
        });
        anchor_failure(&mut record);
        let files = vec![PendingArtifact::evidence(
            TASK_SNAPSHOT_ARTIFACT,
            b"{}\n".to_vec(),
        )];

        let error = complete(record, &dir, files, SystemTime::now(), Instant::now())
            .expect_err("the task snapshot is required evidence");
        assert_eq!(
            (error.stage, error.code),
            (Stage::Internal, Some(ErrorCode::Internal))
        );
        assert!(
            !dir.join("record.json").exists(),
            "a record whose required evidence is missing must not be emitted"
        );
    }

    #[test]
    fn required_candidate_snapshot_write_failure_is_fatal() {
        let (_temp, dir) = blocked_record_dir(PATCH_ARTIFACT);
        let mut record = base_test_record();
        record.candidate = Some(Candidate::patch(
            PATCH_ARTIFACT,
            digest::sha256_digest(b"diff"),
            4,
        ));
        anchor_failure(&mut record);
        let files = vec![PendingArtifact::new(
            PATCH_ARTIFACT,
            ArtifactField::Patch,
            b"diff".to_vec(),
        )];

        let error = complete(record, &dir, files, SystemTime::now(), Instant::now())
            .expect_err("the candidate snapshot is required evidence");
        assert_eq!(
            (error.stage, error.code),
            (Stage::Internal, Some(ErrorCode::Internal))
        );
        assert!(!dir.join("record.json").exists());
    }

    #[test]
    fn optional_log_write_failure_only_warns() {
        let (_temp, dir) = blocked_record_dir(STDOUT_ARTIFACT);
        let mut record = base_test_record();
        record.candidate = Some(Candidate::baseline());
        anchor_failure(&mut record);
        let files = vec![PendingArtifact::new(
            STDOUT_ARTIFACT,
            ArtifactField::Stdout,
            b"logged\n".to_vec(),
        )];

        let outcome = complete(record, &dir, files, SystemTime::now(), Instant::now())
            .expect("optional artifacts must not be fatal");
        assert_eq!(outcome.record.validate(), Ok(()));
        assert!(
            outcome.record.artifacts.stdout.is_none(),
            "artifacts must only name written files"
        );
        assert_eq!(outcome.record.warnings.len(), 1);
        assert!(outcome.record.warnings[0].contains(STDOUT_ARTIFACT));
        assert!(dir.join("record.json").is_file());
        assert!(!dir.join(STDOUT_ARTIFACT).is_file());
    }

    #[test]
    fn bundle_clone_stage_maps_to_the_record_kind() {
        let grade = StageError::new(Stage::TaskInput, ErrorCode::BaselineUnreachable, "missing");
        let mapped = map_input_stage(RecordKind::Grade, grade);
        assert_eq!(
            (mapped.stage, mapped.code),
            (Stage::TaskInput, Some(ErrorCode::BaselineUnreachable))
        );

        let regrade = StageError::new(Stage::TaskInput, ErrorCode::BaselineUnreachable, "missing");
        let mapped = map_input_stage(RecordKind::Regrade, regrade);
        assert_eq!(
            (mapped.stage, mapped.code),
            (Stage::RegradeInput, Some(ErrorCode::BaselineUnreachable))
        );

        let internal = StageError::new(Stage::Internal, ErrorCode::Internal, "boom");
        let mapped = map_input_stage(RecordKind::Regrade, internal);
        assert_eq!(mapped.stage, Stage::Internal);
    }

    #[test]
    fn status_paths_cover_modified_untracked_ignored_and_renamed_entries() {
        let output =
            " M src/shipping.py\0?? tests/new.py\0!! target/out.py\0R  src/a.py\0src/b.py\0";
        assert_eq!(
            parse_status_paths(output),
            vec![
                "src/shipping.py",
                "tests/new.py",
                "target/out.py",
                "src/a.py",
                "src/b.py",
            ]
        );
    }
}
