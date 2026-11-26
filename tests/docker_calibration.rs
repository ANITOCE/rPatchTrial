//! T026/T027: calibration acceptance test against the real fixed image.
//!
//! Run explicitly:
//!
//! ```text
//! cargo test --test docker_calibration -- --ignored --nocapture
//! ```
//!
//! Requires Docker Desktop with the local image
//! `rust:1.91.1@sha256:867f…`. The deterministic sample repository is rebuilt
//! through `scripts/build-sample-repo.ps1` when it is missing or stale. This is
//! acceptance verification for an already implemented pipeline, so the test is
//! expected to be green without a fabricated red step.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use rpatchtrial::digest;
use rpatchtrial::docker::{
    self, CommandFailure, ContainerId, ContainerRunner, ContainerSpec, DockerCli,
    DockerEnvironment, ExecOutput, ImageInspect, ProbeReport, PLATFORM_LINUX_AMD64,
};
use rpatchtrial::error::{ErrorCode, Stage};
use rpatchtrial::grading::{self, CandidateInput, GradeOutcome, GradeRequest};
use rpatchtrial::record::{
    self, CandidateKind, CheckStatus, Cleanup, GradeRecord, Outcome, RecordKind,
};
use rpatchtrial::task::CheckKind;
use serde_json::{json, Value};
use tempfile::TempDir;

const BASELINE_COMMIT: &str = "c1ee7f8237998c7008d629ca991e26b7b22b71b5";
const IMAGE_REFERENCE: &str = "rust:1.91.1";
const IMAGE_DIGEST: &str =
    "sha256:867f1d1162913c401378a8504fb17fe2032c760dc316448766f150a130204aad";
const WORKTREE: &str = "/workspace/repo";

/// Source used to advance the sample repository past the fixed baseline. If
/// the grader incorrectly used the source HEAD, the reference patch would not
/// apply and the target check would fail.
const ADVANCED_SHIPPING_SOURCE: &str = r#""""Shipping fee calculation for the shipping-threshold task."""

FREE_SHIPPING_THRESHOLD_CENTS = 5000
STANDARD_FEE_CENTS = 800


def shipping_fee_cents(subtotal_cents: int) -> int:
    """Return the shipping fee in cents for a cart subtotal in cents."""
    if subtotal_cents > 6000:
        return 0
    return STANDARD_FEE_CENTS
"#;

fn project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn sample_task(root: &Path) -> PathBuf {
    root.join("tasks/shipping-threshold/task.json")
}

fn sample_repo(root: &Path) -> PathBuf {
    root.join("target/sample-repos/shipping-threshold")
}

fn patch_path(root: &Path, name: &str) -> PathBuf {
    root.join("tasks/shipping-threshold/patches").join(name)
}

fn git_output(dir: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "advice.detachedHead=false",
            "-c",
            "core.autocrlf=false",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "gc.auto=0",
        ])
        .args(args)
        .env("GIT_AUTHOR_NAME", "rpatchtrial-calibration")
        .env("GIT_AUTHOR_EMAIL", "calibration@rpatchtrial.local")
        .env("GIT_COMMITTER_NAME", "rpatchtrial-calibration")
        .env("GIT_COMMITTER_EMAIL", "calibration@rpatchtrial.local")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .output()
        .unwrap_or_else(|error| panic!("failed to run git {args:?}: {error}"))
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = git_output(dir, args);
    assert!(
        output.status.success(),
        "git {args:?} failed in {}:\nstdout: {}\nstderr: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stdout).trim(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn git_succeeds(dir: &Path, args: &[&str]) -> bool {
    git_output(dir, args).status.success()
}

fn head_commit(repo: &Path) -> Option<String> {
    let output = git_output(repo, &["rev-parse", "HEAD"]);
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn build_sample_repo(root: &Path) {
    let script = root.join("scripts/build-sample-repo.ps1");
    let mut diagnostics = Vec::new();
    for shell in ["pwsh", "powershell"] {
        let output = Command::new(shell)
            .current_dir(root)
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&script)
            .output();
        match output {
            Ok(output) if output.status.success() => {
                println!("rebuilt the deterministic sample repository with {shell}");
                return;
            }
            Ok(output) => diagnostics.push(format!(
                "{shell} exited {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )),
            Err(error) => diagnostics.push(format!("{shell}: {error}")),
        }
    }
    panic!(
        "cannot build the deterministic sample repository; run \
         `pwsh -File scripts/build-sample-repo.ps1` manually:\n{}",
        diagnostics.join("\n")
    );
}

/// Returns the sample repository, rebuilding it when it is missing, stale or
/// dirty. The deterministic commit must stay identical across rebuilds.
fn ensure_sample_repo(root: &Path) -> PathBuf {
    let repo = sample_repo(root);
    let usable = repo.is_dir()
        && git_succeeds(&repo, &["rev-parse", "--git-dir"])
        && head_commit(&repo).as_deref() == Some(BASELINE_COMMIT)
        && git(&repo, &["status", "--porcelain"]).is_empty();
    if !usable {
        build_sample_repo(root);
    }

    assert_eq!(
        head_commit(&repo).as_deref(),
        Some(BASELINE_COMMIT),
        "the sample repository must sit on the deterministic baseline"
    );
    assert_eq!(git(&repo, &["rev-list", "--count", "HEAD"]), "1");
    assert_eq!(
        git(
            &repo,
            &[
                "for-each-ref",
                "--contains",
                BASELINE_COMMIT,
                "--format=%(refname)"
            ]
        ),
        "refs/heads/main"
    );
    println!(
        "sample repository: {} (HEAD {})",
        repo.display(),
        BASELINE_COMMIT
    );
    repo
}

fn ensure_docker_image() -> ImageInspect {
    let cli = DockerCli::new();
    let image = cli
        .inspect_image(IMAGE_REFERENCE)
        .unwrap_or_else(|failure| {
            panic!("the fixed local image {IMAGE_REFERENCE} is unavailable: {failure:?}")
        });
    assert_eq!(
        image.digest().as_deref(),
        Some(IMAGE_DIGEST),
        "the local image must carry the fixed digest"
    );
    assert_eq!(image.platform, PLATFORM_LINUX_AMD64);
    println!("fixed image: {} ({})", image.id, image.platform);
    image
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to)
        .unwrap_or_else(|error| panic!("cannot create directory {}: {error}", to.display()));
    for entry in fs::read_dir(from)
        .unwrap_or_else(|error| panic!("cannot read directory {}: {error}", from.display()))
    {
        let entry = entry.expect("directory entry");
        let path = entry.path();
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_tree(&path, &target);
        } else {
            fs::copy(&path, &target).unwrap_or_else(|error| {
                panic!(
                    "cannot copy {} to {}: {error}",
                    path.display(),
                    target.display()
                )
            });
        }
    }
}

/// Copies `task.json`, the grading materials and the problem statement into
/// `temp_root` and points the baseline at the sibling `repo` directory.
fn write_task_copy(temp_root: &Path, source_task: &Path) -> PathBuf {
    let source_dir = source_task.parent().expect("task.json has a parent");
    copy_tree(&source_dir.join("grading"), &temp_root.join("grading"));
    fs::copy(source_dir.join("problem.md"), temp_root.join("problem.md"))
        .expect("copy problem statement");

    let bytes = fs::read(source_task).expect("read task.json");
    let mut value: Value = serde_json::from_slice(&bytes).expect("parse task.json");
    value["baseline"]["repository"] = json!("repo");
    let task_file = temp_root.join("task.json");
    fs::write(
        &task_file,
        serde_json::to_vec_pretty(&value).expect("serialize task.json"),
    )
    .expect("write task.json");
    task_file
}

#[derive(Debug, Clone)]
struct StartCall {
    spec: ContainerSpec,
    container: Option<String>,
}

#[derive(Debug, Clone)]
struct ExecCall {
    container: String,
    command: Vec<String>,
}

#[derive(Debug, Clone)]
struct CopyCall {
    container: String,
    host: String,
    dest: String,
}

#[derive(Debug, Default, Clone)]
struct Observations {
    inspected: Vec<String>,
    starts: Vec<StartCall>,
    probes: usize,
    materials: Vec<std::result::Result<bool, CommandFailure>>,
    copies: Vec<CopyCall>,
    execs: Vec<ExecCall>,
    root_execs: Vec<ExecCall>,
    reads: Vec<(String, String)>,
    removals: Vec<(String, bool)>,
}

impl Observations {
    fn containers(&self) -> Vec<String> {
        self.starts
            .iter()
            .filter_map(|start| start.container.clone())
            .collect()
    }

    fn summary(&self) -> Value {
        json!({
            "containers": self.containers(),
            "startedImages": self.starts.iter().map(|start| start.spec.image.clone()).collect::<Vec<_>>(),
            "materialWritesDenied": self.materials.iter().map(|result| match result {
                Ok(denied) => json!(denied),
                Err(_) => Value::Null,
            }).collect::<Vec<_>>(),
            "materialsCopied": self.copies.iter().map(|call| call.dest.clone()).collect::<Vec<_>>(),
            "execCommands": self.execs.iter().map(|call| call.command.clone()).collect::<Vec<_>>(),
            "rootExecCommands": self.root_execs.iter().map(|call| call.command.clone()).collect::<Vec<_>>(),
            "removals": self.removals.iter().map(|(container, removed)| json!({
                "containerId": container,
                "removed": removed,
            })).collect::<Vec<_>>(),
        })
    }
}

/// Wraps the real [`DockerCli`] and records the operations the orchestrator
/// performs, so the test can prove the read-only and cleanup checks actually
/// ran against each container.
struct RecordingRunner {
    inner: DockerCli,
    observed: RefCell<Observations>,
}

impl RecordingRunner {
    fn new() -> Self {
        Self {
            inner: DockerCli::new(),
            observed: RefCell::new(Observations::default()),
        }
    }

    fn observations(self) -> Observations {
        self.observed.into_inner()
    }
}

impl ContainerRunner for RecordingRunner {
    fn inspect_image(&self, reference: &str) -> std::result::Result<ImageInspect, CommandFailure> {
        self.observed
            .borrow_mut()
            .inspected
            .push(reference.to_string());
        self.inner.inspect_image(reference)
    }

    fn environment(&self) -> DockerEnvironment {
        self.inner.environment()
    }

    fn start(&self, spec: &ContainerSpec) -> std::result::Result<ContainerId, CommandFailure> {
        let result = self.inner.start(spec);
        let container = result.as_ref().ok().map(|id| id.0.clone());
        self.observed.borrow_mut().starts.push(StartCall {
            spec: spec.clone(),
            container,
        });
        result
    }

    fn probe_workspace(
        &self,
        container: &ContainerId,
    ) -> std::result::Result<ProbeReport, CommandFailure> {
        self.observed.borrow_mut().probes += 1;
        self.inner.probe_workspace(container)
    }

    fn materials_write_denied(
        &self,
        container: &ContainerId,
        root: &str,
    ) -> std::result::Result<bool, CommandFailure> {
        let result = self.inner.materials_write_denied(container, root);
        self.observed.borrow_mut().materials.push(result.clone());
        result
    }

    fn copy_in(
        &self,
        container: &ContainerId,
        host: &Path,
        dest: &str,
    ) -> std::result::Result<(), CommandFailure> {
        let result = self.inner.copy_in(container, host, dest);
        self.observed.borrow_mut().copies.push(CopyCall {
            container: container.0.clone(),
            host: host.to_string_lossy().into_owned(),
            dest: dest.to_string(),
        });
        result
    }

    fn exec(
        &self,
        container: &ContainerId,
        command: &[String],
        timeout: std::time::Duration,
    ) -> std::result::Result<ExecOutput, CommandFailure> {
        let result = self.inner.exec(container, command, timeout);
        self.observed.borrow_mut().execs.push(ExecCall {
            container: container.0.clone(),
            command: command.to_vec(),
        });
        result
    }

    fn exec_as_root(
        &self,
        container: &ContainerId,
        command: &[String],
        timeout: std::time::Duration,
    ) -> std::result::Result<ExecOutput, CommandFailure> {
        let result = self.inner.exec_as_root(container, command, timeout);
        self.observed.borrow_mut().root_execs.push(ExecCall {
            container: container.0.clone(),
            command: command.to_vec(),
        });
        result
    }

    fn read_file(
        &self,
        container: &ContainerId,
        path: &str,
    ) -> std::result::Result<Vec<u8>, CommandFailure> {
        let result = self.inner.read_file(container, path);
        self.observed
            .borrow_mut()
            .reads
            .push((container.0.clone(), path.to_string()));
        result
    }

    fn remove(&self, container: &ContainerId) -> std::result::Result<(), CommandFailure> {
        let result = self.inner.remove(container);
        self.observed
            .borrow_mut()
            .removals
            .push((container.0.clone(), result.is_ok()));
        result
    }
}

fn run_grade(
    task: &Path,
    candidate: CandidateInput,
    records_dir: &Path,
) -> (GradeOutcome, Observations) {
    let request = GradeRequest {
        task_file: task.to_path_buf(),
        candidate,
        records_dir: records_dir.to_path_buf(),
        timeout_seconds: None,
    };
    let runner = RecordingRunner::new();
    let outcome = grading::grade(&request, &runner).expect("grading must produce a written record");
    (outcome, runner.observations())
}

fn container_exists(id: &str) -> bool {
    Command::new("docker")
        .args(["container", "inspect", "--format", "{{.Id}}", id])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn outcome_name(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Passed => "passed",
        Outcome::Failed => "failed",
        Outcome::Error => "error",
    }
}

fn check_text(record: &GradeRecord) -> String {
    record
        .checks
        .iter()
        .map(|check| {
            let status = match (check.executed, check.status) {
                (true, Some(CheckStatus::Pass)) => "pass",
                (true, Some(CheckStatus::Fail)) => "fail",
                _ => "not-run",
            };
            format!("{}:{status}", check.id)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn print_case(label: &str, outcome: &GradeOutcome) {
    println!(
        "\n[{label}] exit={} outcome={} stage={} code={}\n  record: {}\n  checks: {}",
        outcome.exit_code,
        outcome_name(outcome.record.outcome),
        outcome.record.stage.map(Stage::as_str).unwrap_or("none"),
        outcome
            .record
            .error
            .as_ref()
            .and_then(|error| error.code)
            .map(ErrorCode::as_str)
            .unwrap_or("none"),
        outcome.record_dir.display(),
        check_text(&outcome.record),
    );
}

fn assert_written(outcome: &GradeOutcome) {
    let validation = outcome.record.validate();
    assert_eq!(
        validation,
        Ok(()),
        "record must satisfy the contract rules: {validation:?}"
    );
    let stored = record::read_record(&outcome.record_dir).expect("record.json must be readable");
    assert_eq!(stored, outcome.record, "record.json must round-trip");
    assert_eq!(
        outcome
            .record_dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
        Some(outcome.record.record_id.clone()),
        "record directory leaf must equal recordId"
    );
}

fn assert_checks(record: &GradeRecord, expected: &[(&str, CheckKind, CheckStatus)]) {
    assert_eq!(
        record.checks.len(),
        expected.len(),
        "check count must follow expectedChecks"
    );
    for (index, (id, kind, status)) in expected.iter().enumerate() {
        let check = &record.checks[index];
        assert_eq!(&check.id, id);
        assert_eq!(check.kind, *kind);
        assert!(check.executed, "{id} must be executed");
        assert_eq!(check.status, Some(*status), "{id} status");
    }
}

fn assert_patch_snapshot(outcome: &GradeOutcome, patch: &Path) {
    let bytes = fs::read(patch).expect("patch must be readable");
    let candidate = outcome.record.candidate.as_ref().expect("candidate");
    assert_eq!(candidate.kind, CandidateKind::Patch);
    assert_eq!(
        candidate.file_name.as_deref(),
        patch.file_name().and_then(|name| name.to_str())
    );
    assert_eq!(candidate.bytes, Some(bytes.len() as u64));
    let expected_digest = digest::sha256_digest(&bytes);
    assert_eq!(candidate.sha256.as_deref(), Some(expected_digest.as_str()));
    let artifact = outcome
        .record
        .artifacts
        .patch
        .as_deref()
        .expect("patch candidate stores a patch artifact");
    assert_eq!(
        fs::read(outcome.record_dir.join(artifact)).expect("patch artifact"),
        bytes
    );
}

fn assert_container_run(label: &str, outcome: &GradeOutcome, observed: &Observations) {
    assert_written(outcome);
    let record = &outcome.record;
    assert_eq!(record.kind, RecordKind::Grade);
    assert_eq!(
        record.environment.baseline_sha.as_deref(),
        Some(BASELINE_COMMIT),
        "{label}: the fixed commit must be checked out"
    );
    assert_eq!(
        record.environment.image_platform.as_deref(),
        Some(PLATFORM_LINUX_AMD64)
    );
    assert!(
        record
            .environment
            .image_id
            .as_deref()
            .is_some_and(|id| !id.is_empty()),
        "{label}: image id"
    );
    assert!(
        record
            .environment
            .docker_context
            .as_deref()
            .is_some_and(|value| !value.is_empty()),
        "{label}: docker context"
    );
    assert!(
        record
            .environment
            .docker_server_version
            .as_deref()
            .is_some_and(|value| !value.is_empty()),
        "{label}: docker server version"
    );
    assert_eq!(record.config.timeout_seconds, Some(120));

    assert!(
        record.cleanup.attempted,
        "{label}: cleanup must be attempted"
    );
    assert_eq!(
        record.cleanup.container_removed,
        Some(true),
        "{label}: container must be removed"
    );
    assert_eq!(record.cleanup.message, None);
    assert!(
        record.warnings.is_empty(),
        "{label}: unexpected warnings: {:?}",
        record.warnings
    );

    let containers = observed.containers();
    assert_eq!(containers.len(), 1, "{label}: exactly one container");
    let container = containers[0].as_str();
    assert_eq!(
        record.environment.container_id.as_deref(),
        Some(container),
        "{label}: recorded container id"
    );
    assert_eq!(
        observed.materials,
        vec![
            Ok::<bool, CommandFailure>(true),
            Ok::<bool, CommandFailure>(true)
        ],
        "{label}: /grading and /inputs must reject writes by the grading user"
    );
    assert!(
        observed.root_execs.iter().any(|call| {
            call.container == container
                && call.command.len() >= 5
                && call.command[0] == "chmod"
                && call.command[1] == "-R"
                && call.command[2] == "a-w"
                && call.command[3] == "/grading"
                && call.command[4] == "/inputs"
        }),
        "{label}: both roots must be sealed read-only as root before the write probe"
    );
    assert!(
        observed.probes >= 1,
        "{label}: workspace readiness must be probed"
    );
    assert_eq!(
        observed.removals,
        vec![(container.to_string(), true)],
        "{label}: cleanup result"
    );
    assert!(
        !container_exists(container),
        "{label}: container {container} still exists after cleanup"
    );

    assert_eq!(observed.starts.len(), 1);
    let args = docker::run_args(&observed.starts[0].spec);
    assert!(
        args.iter().any(|arg| arg == "--pull=never"),
        "{label}: docker run must never pull"
    );
    let platform = args.iter().position(|arg| arg == "--platform");
    assert_eq!(
        platform
            .and_then(|index| args.get(index + 1))
            .map(String::as_str),
        Some(PLATFORM_LINUX_AMD64)
    );
    assert_eq!(
        observed.starts[0].spec.image,
        format!("{IMAGE_REFERENCE}@{IMAGE_DIGEST}")
    );

    for call in &observed.execs {
        assert_eq!(call.container, container, "{label}: exec container");
    }
    for call in &observed.copies {
        assert_eq!(call.container, container, "{label}: copy container");
        let host_name = Path::new(&call.host)
            .file_name()
            .and_then(|name| name.to_str())
            .expect("copy source has a file name");
        let dest_name = Path::new(&call.dest)
            .file_name()
            .and_then(|name| name.to_str())
            .expect("copy destination has a file name");
        assert!(
            dest_name == host_name
                || (dest_name == "candidate.patch" && host_name.ends_with(".patch")),
            "{label}: unexpected copy {host_name} -> {dest_name}"
        );
    }
    for (copy_container, _) in &observed.reads {
        assert_eq!(copy_container, container, "{label}: read container");
    }
    assert!(
        observed
            .execs
            .iter()
            .any(|call| call.command.iter().any(|arg| arg == WORKTREE)),
        "{label}: the candidate workspace must be created"
    );
    assert!(
        observed
            .copies
            .iter()
            .any(|call| call.dest == "/inputs/baseline.bundle"),
        "{label}: the baseline bundle must be copied"
    );
    assert!(
        observed
            .copies
            .iter()
            .any(|call| call.dest == "/grading/run_checks.py"),
        "{label}: the grading materials must be copied"
    );

    assert_eq!(record.artifacts.dir, ".");
    for name in [
        &record.artifacts.results,
        &record.artifacts.stdout,
        &record.artifacts.stderr,
    ] {
        let name = name.as_deref().expect("artifact name");
        assert!(
            outcome.record_dir.join(name).is_file(),
            "{label}: artifact {name} must be written"
        );
    }
}

fn record_summary(label: &str, outcome: &GradeOutcome, observed: &Observations) -> Value {
    let mut value = serde_json::to_value(&outcome.record).expect("record JSON");
    if let Some(object) = value.as_object_mut() {
        object.insert("case".to_string(), json!(label));
        object.insert(
            "recordDir".to_string(),
            json!(outcome.record_dir.to_string_lossy()),
        );
        object.insert("exitCode".to_string(), json!(outcome.exit_code));
        object.insert("observations".to_string(), observed.summary());
    }
    value
}

#[test]
#[ignore = "requires Docker Desktop with the fixed local image and the deterministic sample repository"]
fn calibration_controls_match_expected_verdicts() {
    let root = project_root();
    let image = ensure_docker_image();
    let repo = ensure_sample_repo(&root);
    let task = sample_task(&root);
    let reference = patch_path(&root, "reference.patch");
    let regression = patch_path(&root, "regression-candidate.patch");

    let task_value: Value =
        serde_json::from_slice(&fs::read(&task).expect("task.json")).expect("parse task.json");
    assert_eq!(task_value["baseline"]["commit"], json!(BASELINE_COMMIT));
    assert_eq!(task_value["image"]["digest"], json!(IMAGE_DIGEST));
    assert_eq!(task_value["image"]["platform"], json!(PLATFORM_LINUX_AMD64));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), BASELINE_COMMIT);

    for patch in [&reference, &regression] {
        let bytes = fs::read(patch).expect("patch must be readable");
        assert!(
            !bytes.contains(&b'\r'),
            "{} must use LF line endings",
            patch.display()
        );
        let output = git_output(
            &repo,
            &["apply", "--check", patch.to_str().expect("patch path")],
        );
        assert!(
            output.status.success(),
            "{} must apply to the deterministic baseline:\n{}",
            patch.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
        println!(
            "apply-check {}: ok",
            patch.file_name().expect("patch name").to_string_lossy()
        );
    }

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    let run_root = root
        .join("target/calibration-runs")
        .join(format!("{stamp}-{}", std::process::id()));
    fs::create_dir_all(&run_root).expect("calibration run directory");
    println!("calibration run root: {}", run_root.display());

    let mut cases: Vec<Value> = Vec::new();
    let normal_records = run_root.join("normal");

    let (baseline, observed) = run_grade(&task, CandidateInput::Baseline, &normal_records);
    assert_eq!(baseline.exit_code, 1);
    assert_eq!(baseline.record.outcome, Outcome::Failed);
    assert_eq!(baseline.record.stage, None);
    assert!(baseline.record.error.is_none());
    assert_eq!(
        baseline
            .record
            .candidate
            .as_ref()
            .map(|candidate| candidate.kind),
        Some(CandidateKind::Baseline)
    );
    assert!(baseline.record.artifacts.patch.is_none());
    assert_checks(
        &baseline.record,
        &[
            ("goal-5000", CheckKind::Goal, CheckStatus::Fail),
            ("regression-4999", CheckKind::Regression, CheckStatus::Pass),
            ("regression-5001", CheckKind::Regression, CheckStatus::Pass),
        ],
    );
    assert_container_run("baseline", &baseline, &observed);
    print_case("baseline", &baseline);
    cases.push(record_summary("baseline", &baseline, &observed));

    let (first, first_observed) = run_grade(
        &task,
        CandidateInput::Patch(reference.clone()),
        &normal_records,
    );
    assert_eq!(first.exit_code, 0);
    assert_eq!(first.record.outcome, Outcome::Passed);
    assert_eq!(first.record.stage, None);
    assert!(first.record.error.is_none());
    assert_checks(
        &first.record,
        &[
            ("goal-5000", CheckKind::Goal, CheckStatus::Pass),
            ("regression-4999", CheckKind::Regression, CheckStatus::Pass),
            ("regression-5001", CheckKind::Regression, CheckStatus::Pass),
        ],
    );
    assert_patch_snapshot(&first, &reference);
    assert_container_run("reference-1", &first, &first_observed);
    print_case("reference-1", &first);
    cases.push(record_summary("reference-1", &first, &first_observed));

    let (second, second_observed) = run_grade(
        &task,
        CandidateInput::Patch(reference.clone()),
        &normal_records,
    );
    assert_eq!(second.exit_code, 0);
    assert_eq!(second.record.outcome, Outcome::Passed);
    assert_checks(
        &second.record,
        &[
            ("goal-5000", CheckKind::Goal, CheckStatus::Pass),
            ("regression-4999", CheckKind::Regression, CheckStatus::Pass),
            ("regression-5001", CheckKind::Regression, CheckStatus::Pass),
        ],
    );
    assert_container_run("reference-2", &second, &second_observed);

    let first_task = first.record.task.as_ref().expect("task snapshot");
    let second_task = second.record.task.as_ref().expect("task snapshot");
    assert_eq!(first_task, second_task);
    assert_eq!(first_task.baseline_commit, BASELINE_COMMIT);
    assert_eq!(first_task.image_digest, IMAGE_DIGEST);
    assert_eq!(first_task.tests_digest, second_task.tests_digest);
    assert_eq!(first.record.checks, second.record.checks);
    assert_eq!(first.record.config, second.record.config);
    assert_ne!(first.record.record_id, second.record.record_id);
    assert_ne!(first.record_dir, second.record_dir);
    let first_container = first
        .record
        .environment
        .container_id
        .clone()
        .expect("container id");
    let second_container = second
        .record
        .environment
        .container_id
        .clone()
        .expect("container id");
    assert_ne!(
        first_container, second_container,
        "each grade must use a fresh container and workspace"
    );
    assert_eq!(
        first.record.environment.image_id, second.record.environment.image_id,
        "both grades must use the same fixed image"
    );
    assert_eq!(
        first_observed.starts[0].spec,
        second_observed.starts[0].spec
    );
    print_case("reference-2", &second);
    println!(
        "two normal grades: identical task snapshot and checks, containers {first_container} vs {second_container}"
    );
    cases.push(record_summary("reference-2", &second, &second_observed));

    let (rejected, rejected_observed) = run_grade(
        &task,
        CandidateInput::Patch(regression.clone()),
        &normal_records,
    );
    assert_eq!(rejected.exit_code, 1);
    assert_eq!(rejected.record.outcome, Outcome::Failed);
    assert_eq!(rejected.record.stage, None);
    assert!(rejected.record.error.is_none());
    assert_checks(
        &rejected.record,
        &[
            ("goal-5000", CheckKind::Goal, CheckStatus::Pass),
            ("regression-4999", CheckKind::Regression, CheckStatus::Fail),
            ("regression-5001", CheckKind::Regression, CheckStatus::Pass),
        ],
    );
    let detail = rejected.record.checks[1]
        .detail
        .as_deref()
        .expect("the failing regression check explains itself");
    assert!(
        detail.contains("4999"),
        "regression-4999 detail must mention the 4999 subtotal: {detail}"
    );
    assert_patch_snapshot(&rejected, &regression);
    assert_container_run("regression-candidate", &rejected, &rejected_observed);
    print_case("regression-candidate", &rejected);
    cases.push(record_summary(
        "regression-candidate",
        &rejected,
        &rejected_observed,
    ));

    // Source HEAD advance: the fixed baseline stays reachable but the source
    // repository HEAD becomes a commit whose code is not the graded baseline.
    let head_temp = TempDir::new().expect("tempdir");
    let head_repo = head_temp.path().join("repo");
    let clone_source = repo.to_string_lossy().into_owned();
    let clone_destination = head_repo.to_string_lossy().into_owned();
    git(&root, &["clone", "-q", &clone_source, &clone_destination]);
    assert_eq!(head_commit(&head_repo).as_deref(), Some(BASELINE_COMMIT));
    let head_task = write_task_copy(head_temp.path(), &task);

    let (before_advance, before_observed) = run_grade(
        &head_task,
        CandidateInput::Patch(reference.clone()),
        &run_root.join("head-advance/before"),
    );
    assert_eq!(before_advance.exit_code, 0);
    assert_eq!(before_advance.record.outcome, Outcome::Passed);
    assert_eq!(
        before_advance.record.environment.baseline_sha.as_deref(),
        Some(BASELINE_COMMIT)
    );
    assert_container_run("head-advance-before", &before_advance, &before_observed);
    print_case("head-advance-before", &before_advance);
    cases.push(record_summary(
        "head-advance-before",
        &before_advance,
        &before_observed,
    ));

    fs::write(head_repo.join("shipping.py"), ADVANCED_SHIPPING_SOURCE)
        .expect("advance the source HEAD");
    git(&head_repo, &["add", "shipping.py"]);
    git(&head_repo, &["commit", "-q", "-m", "advance source HEAD"]);
    let advanced_head = git(&head_repo, &["rev-parse", "HEAD"]);
    assert_ne!(advanced_head, BASELINE_COMMIT);
    let containing_refs = git(
        &head_repo,
        &[
            "for-each-ref",
            "--contains",
            BASELINE_COMMIT,
            "--format=%(refname)",
        ],
    );
    assert!(
        containing_refs
            .lines()
            .any(|reference| reference == "refs/heads/main"),
        "the fixed baseline must remain reachable from the source repository: {containing_refs}"
    );
    println!("source HEAD advanced from {BASELINE_COMMIT} to {advanced_head}");

    let (after_advance, after_observed) = run_grade(
        &head_task,
        CandidateInput::Patch(reference.clone()),
        &run_root.join("head-advance/after"),
    );
    assert_eq!(after_advance.exit_code, 0);
    assert_eq!(after_advance.record.outcome, Outcome::Passed);
    assert_eq!(
        after_advance.record.environment.baseline_sha.as_deref(),
        Some(BASELINE_COMMIT),
        "the fixed commit must still be checked out after the source HEAD advances"
    );
    assert_eq!(
        after_advance
            .record
            .task
            .as_ref()
            .map(|snapshot| snapshot.baseline_commit.as_str()),
        Some(BASELINE_COMMIT)
    );
    assert_checks(
        &after_advance.record,
        &[
            ("goal-5000", CheckKind::Goal, CheckStatus::Pass),
            ("regression-4999", CheckKind::Regression, CheckStatus::Pass),
            ("regression-5001", CheckKind::Regression, CheckStatus::Pass),
        ],
    );
    assert_container_run("head-advance-after", &after_advance, &after_observed);
    assert_ne!(
        before_advance.record.environment.container_id,
        after_advance.record.environment.container_id
    );
    print_case("head-advance-after", &after_advance);
    cases.push(record_summary(
        "head-advance-after",
        &after_advance,
        &after_observed,
    ));

    // Object present but unreachable: for-each-ref --contains is empty while
    // cat-file still finds the commit object.
    let orphan_temp = TempDir::new().expect("tempdir");
    let orphan_repo = orphan_temp.path().join("repo");
    let orphan_source = repo.to_string_lossy().into_owned();
    let orphan_destination = orphan_repo.to_string_lossy().into_owned();
    git(&root, &["clone", "-q", &orphan_source, &orphan_destination]);
    git(&orphan_repo, &["remote", "remove", "origin"]);
    git(&orphan_repo, &["checkout", "-q", "--orphan", "unrelated"]);
    git(&orphan_repo, &["commit", "-q", "-m", "unrelated history"]);
    git(&orphan_repo, &["branch", "-D", "main"]);
    git(&orphan_repo, &["branch", "-m", "main"]);
    let orphan_head = git(&orphan_repo, &["rev-parse", "HEAD"]);
    assert_ne!(orphan_head, BASELINE_COMMIT);
    assert!(
        git_succeeds(
            &orphan_repo,
            &["cat-file", "-e", &format!("{BASELINE_COMMIT}^{{commit}}")]
        ),
        "the baseline object must still exist"
    );
    let refs = git(
        &orphan_repo,
        &[
            "for-each-ref",
            "--contains",
            BASELINE_COMMIT,
            "--format=%(refname)",
        ],
    );
    assert!(
        refs.is_empty(),
        "the baseline must have no containing ref: {refs}"
    );
    println!("unreachable counterexample: object present, containing refs = none");
    let unreachable_task = write_task_copy(orphan_temp.path(), &task);

    let (unreachable, unreachable_observed) = run_grade(
        &unreachable_task,
        CandidateInput::Baseline,
        &run_root.join("unreachable"),
    );
    assert_eq!(unreachable.exit_code, 2);
    assert_eq!(unreachable.record.outcome, Outcome::Error);
    assert_eq!(unreachable.record.stage, Some(Stage::TaskInput));
    assert_eq!(
        unreachable
            .record
            .error
            .as_ref()
            .and_then(|error| error.code),
        Some(ErrorCode::BaselineUnreachable)
    );
    assert!(unreachable.record.task.is_some());
    assert_eq!(
        unreachable
            .record
            .candidate
            .as_ref()
            .map(|candidate| candidate.kind),
        Some(CandidateKind::Baseline)
    );
    assert_eq!(unreachable.record.config.timeout_seconds, Some(120));
    assert_eq!(unreachable.record.cleanup, Cleanup::not_attempted());
    assert_eq!(unreachable.record.environment.container_id, None);
    assert_eq!(unreachable.record.environment.baseline_sha, None);
    assert_eq!(unreachable.record.environment.image_id, None);
    assert_eq!(unreachable.record.environment.docker_context, None);
    assert_eq!(unreachable.record.checks.len(), 3);
    assert!(
        unreachable
            .record
            .checks
            .iter()
            .all(|check| !check.executed && check.status.is_none()),
        "no check may be executed when the baseline is unreachable"
    );
    assert_written(&unreachable);
    assert!(unreachable_observed.inspected.is_empty());
    assert!(unreachable_observed.starts.is_empty());
    assert!(unreachable_observed.materials.is_empty());
    assert!(unreachable_observed.copies.is_empty());
    assert!(unreachable_observed.removals.is_empty());
    print_case("unreachable-commit", &unreachable);
    cases.push(record_summary(
        "unreachable-commit",
        &unreachable,
        &unreachable_observed,
    ));

    let summary = json!({
        "generatedAtUnixSeconds": stamp,
        "runRoot": run_root.to_string_lossy(),
        "baselineCommit": BASELINE_COMMIT,
        "image": {
            "reference": IMAGE_REFERENCE,
            "digest": IMAGE_DIGEST,
            "id": image.id,
            "platform": image.platform,
        },
        "patchApplyCheck": {
            "reference": reference.to_string_lossy(),
            "regressionCandidate": regression.to_string_lossy(),
        },
        "sourceHeadAdvance": {
            "baselineCommit": BASELINE_COMMIT,
            "advancedHead": advanced_head,
            "fixedCommitStillCheckedOut": true,
        },
        "unreachableCounterexample": {
            "baselineObjectPresent": true,
            "containingRefs": [],
            "stage": "task-input",
            "code": "baseline-unreachable",
            "containerStarted": false,
        },
        "cases": cases,
    });
    let summary_path = run_root.join("calibration-summary.json");
    fs::write(
        &summary_path,
        serde_json::to_vec_pretty(&summary).expect("serialize calibration summary"),
    )
    .expect("write calibration summary");
    println!("\ncalibration summary: {}", summary_path.display());
    println!("calibration run root: {}", run_root.display());
}
