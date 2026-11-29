//! T024/T028: real-container acceptance for the scripted agent loop.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rpatchtrial::docker::{
    CommandFailure, ContainerId, ContainerRunner, ContainerSpec, DockerCli, DockerEnvironment,
    ExecOutput, ImageInspect, ProbeReport, WriteFileFailure,
};
use rpatchtrial::run::{run, RunRequest};
use rpatchtrial::run_record::EndReason;
use serde_json::Value;
use tempfile::TempDir;

const BASELINE: &str = "c1ee7f8237998c7008d629ca991e26b7b22b71b5";
const SENTINEL: &str = "rpt-isolation-marker-7f3a9c";

fn path(relative: &str) -> PathBuf {
    std::env::current_dir().unwrap().join(relative)
}

struct InspectingRunner {
    inner: DockerCli,
    observations: RefCell<Vec<String>>,
}

impl InspectingRunner {
    fn new() -> Self {
        Self {
            inner: DockerCli::new(),
            observations: RefCell::new(Vec::new()),
        }
    }

    fn observe(&self, container: &ContainerId) {
        let command = vec![
            "sh".to_string(),
            "-c".to_string(),
            "stat -c %u /workspace/repo/shipping.py 2>/dev/null; \
             if [ -w /inputs ]; then echo inputs-writable; else echo inputs-readonly; fi; \
             if [ -w /grading ]; then echo grading-writable; else echo grading-readonly; fi"
                .to_string(),
        ];
        if let Ok(output) = self
            .inner
            .exec(container, &command, Duration::from_secs(10))
        {
            self.observations
                .borrow_mut()
                .push(output.stdout.trim().to_string());
        }
    }
}

impl ContainerRunner for InspectingRunner {
    fn inspect_image(&self, reference: &str) -> Result<ImageInspect, CommandFailure> {
        self.inner.inspect_image(reference)
    }

    fn environment(&self) -> DockerEnvironment {
        self.inner.environment()
    }

    fn start(&self, spec: &ContainerSpec) -> Result<ContainerId, CommandFailure> {
        self.inner.start(spec)
    }

    fn probe_workspace(&self, container: &ContainerId) -> Result<ProbeReport, CommandFailure> {
        self.inner.probe_workspace(container)
    }

    fn materials_write_denied(
        &self,
        container: &ContainerId,
        root: &str,
    ) -> Result<bool, CommandFailure> {
        self.inner.materials_write_denied(container, root)
    }

    fn copy_in(
        &self,
        container: &ContainerId,
        host: &Path,
        dest: &str,
    ) -> Result<(), CommandFailure> {
        self.inner.copy_in(container, host, dest)
    }

    fn exec(
        &self,
        container: &ContainerId,
        command: &[String],
        timeout: Duration,
    ) -> Result<ExecOutput, CommandFailure> {
        self.inner.exec(container, command, timeout)
    }

    fn exec_as_root(
        &self,
        container: &ContainerId,
        command: &[String],
        timeout: Duration,
    ) -> Result<ExecOutput, CommandFailure> {
        self.inner.exec_as_root(container, command, timeout)
    }

    fn read_file(&self, container: &ContainerId, path: &str) -> Result<Vec<u8>, CommandFailure> {
        self.inner.read_file(container, path)
    }

    fn write_file(
        &self,
        container: &ContainerId,
        path: &str,
        contents: &[u8],
        timeout: std::time::Duration,
    ) -> Result<(), WriteFileFailure> {
        self.inner.write_file(container, path, contents, timeout)
    }

    fn container_exists(&self, container: &ContainerId) -> Result<bool, CommandFailure> {
        self.inner.container_exists(container)
    }

    fn remove(&self, container: &ContainerId) -> Result<(), CommandFailure> {
        self.observe(container);
        self.inner.remove(container)
    }
}

fn request(temp: &TempDir, task: &str, script: &str) -> RunRequest {
    RunRequest {
        task_file: path(task),
        config_file: path("tasks/shipping-threshold/run-config.example.json"),
        records_dir: temp.path().to_path_buf(),
        model_script: Some(path(script)),
    }
}

#[test]
#[ignore]
fn scripted_run_uses_a_real_container_writes_as_65534_and_cleans_up() {
    let temp = TempDir::new().unwrap();
    let runner = InspectingRunner::new();
    let outcome = run(
        &request(
            &temp,
            "tasks/shipping-threshold/task.json",
            "tasks/shipping-threshold/fixtures/agent-scripts/fix-and-commit.json",
        ),
        &runner,
    )
    .expect("real run writes a record");
    assert_eq!(outcome.exit_code, 0, "{:?}", outcome.record.error);
    assert_eq!(outcome.record.end_reason, EndReason::Submitted);
    assert!(outcome.record.cleanup.verified);
    assert_eq!(
        outcome.record.environment.baseline_sha.as_deref(),
        Some(BASELINE)
    );
    let grading = outcome.record.grading.as_ref().expect("grading");
    assert!(grading.regradable);
    assert!(grading.checks.iter().all(|check| check.executed));
    let observations = runner.observations.borrow();
    assert!(!observations.is_empty());
    let observation = observations.last().unwrap();
    assert!(observation.contains("65534"), "{observation}");
    assert!(observation.contains("inputs-readonly"), "{observation}");
    assert!(observation.contains("grading-readonly"), "{observation}");
}

#[test]
#[ignore]
fn real_container_isolation_positive_and_negative_controls() {
    let first_records = TempDir::new().unwrap();
    let runner = DockerCli::new();
    let first = run(
        &request(
            &first_records,
            "tasks/shipping-threshold/fixtures/task.probe-checks.json",
            "tasks/shipping-threshold/fixtures/agent-scripts/isolation-first.json",
        ),
        &runner,
    )
    .expect("first isolation run");
    assert_eq!(first.exit_code, 0, "{:?}", first.record.error);
    let write = first
        .record
        .tools
        .iter()
        .find(|tool| tool.name == "write_file" && tool.input["path"] == "marker.tmp")
        .expect("marker write");
    assert!(write.ok);
    let read = first
        .record
        .tools
        .iter()
        .find(|tool| tool.name == "read_file" && tool.input["path"] == "marker.tmp")
        .expect("marker read");
    assert!(read.ok);
    assert!(read.output.contains(SENTINEL));
    let candidate = std::fs::read(first.record_dir.join("candidate.patch")).unwrap();
    assert!(!String::from_utf8_lossy(&candidate).contains(SENTINEL));
    let grading = first.record.grading.as_ref().expect("grading");
    assert!(grading.regradable);
    let record_dir = PathBuf::from(grading.record_dir.as_ref().unwrap());
    let stdout = std::fs::read_to_string(record_dir.join("stdout.log")).expect("stdout log");
    let probe_line = stdout
        .lines()
        .find(|line| line.starts_with("PROBE "))
        .expect("PROBE line");
    let probe: Value = serde_json::from_str(&probe_line["PROBE ".len()..]).expect("probe JSON");
    assert_eq!(probe["baseline"], BASELINE);
    assert_eq!(probe["workspaceHits"], serde_json::json!([]));
    assert_eq!(probe["inputsHits"], serde_json::json!([]));
    assert_eq!(probe["gradingHits"], serde_json::json!([]));
    assert!(probe["error"].is_null(), "{probe}");
    assert_eq!(
        first.record.environment.baseline_sha.as_deref(),
        Some(BASELINE)
    );

    let second_records = TempDir::new().unwrap();
    let second = run(
        &request(
            &second_records,
            "tasks/shipping-threshold/task.json",
            "tasks/shipping-threshold/fixtures/agent-scripts/isolation-second.json",
        ),
        &runner,
    )
    .expect("second isolation run");
    assert_eq!(second.exit_code, 3);
    assert_eq!(second.record.end_reason, EndReason::EndedWithoutCandidate);
    assert_eq!(
        second.record.tools[0].error_code,
        Some(rpatchtrial::run_record::ToolErrorCode::NotFound)
    );
    assert_eq!(
        second.record.environment.baseline_sha.as_deref(),
        Some(BASELINE)
    );
    assert!(second.record.cleanup.verified);
}
