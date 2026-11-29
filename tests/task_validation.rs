//! T007: task record parsing, structural validation, path anchors and
//! materials digest verification.

use std::fs;
use std::path::{Path, PathBuf};

use rpatchtrial::error::{ErrorCode, Stage, StageError};
use rpatchtrial::task::{self, ResolvedTaskPaths};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn digest_pattern(ch: char) -> String {
    format!("sha256:{}", ch.to_string().repeat(64))
}

fn valid_json(tests_digest: &str) -> Value {
    json!({
        "schemaVersion": 1,
        "taskId": "shipping-threshold",
        "taskVersion": "1.0.0",
        "problemStatement": "problem.md",
        "baseline": { "repository": "repo-src", "commit": COMMIT },
        "image": {
            "reference": "rust:1.91.1",
            "digest": digest_pattern('a'),
            "platform": "linux/amd64"
        },
        "grading": {
            "materialsDir": "grading",
            "testsDigest": tests_digest,
            "entrypoint": ["python3", "/grading/run_checks.py", "{results}"],
            "resultsPath": "/workspace/results.jsonl",
            "workspace": "/workspace",
            "worktree": "/workspace/repo"
        },
        "expectedChecks": [
            { "id": "goal-5000", "kind": "goal", "description": "fee at 5000" },
            { "id": "regression-4999", "kind": "regression", "description": "fee at 4999" },
            { "id": "regression-5001", "kind": "regression", "description": "fee at 5001" }
        ],
        "allowedPaths": ["src/shipping.py"],
        "timeouts": { "gradingSeconds": 600 },
        "budgets": { "agentWallClockSeconds": 900, "maxModelRequests": 40 }
    })
}

fn to_bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("serialize task json")
}

fn parse_value(value: &Value) -> Result<task::TaskRecord, StageError> {
    task::parse_task(&to_bytes(value))
}

fn validate_value(value: &Value) -> Result<(), StageError> {
    parse_value(value)?.validate_structure()
}

fn violation(value: &Value) -> Option<(Stage, Option<ErrorCode>)> {
    validate_value(value)
        .err()
        .map(|error| (error.stage, error.code))
}

fn assert_schema_violation(value: &Value) {
    assert_eq!(
        violation(value),
        Some((Stage::TaskInput, Some(ErrorCode::TaskSchema))),
        "expected a task-input/task-schema violation"
    );
}

fn without(object: &Value, key: &str) -> Value {
    let mut copy = object.clone();
    copy.as_object_mut().expect("task object").remove(key);
    copy
}

fn sha_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
    for entry in fs::read_dir(dir).expect("read materials dir") {
        let path = entry.expect("materials entry").path();
        if path.is_dir() {
            collect_files(root, &path, out);
        } else {
            let relative = path
                .strip_prefix(root)
                .expect("relative path")
                .components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push((relative, fs::read(&path).expect("read materials file")));
        }
    }
}

fn materials_digest_of(dir: &Path) -> String {
    let mut files = Vec::new();
    collect_files(dir, dir, &mut files);
    files.sort_by(|left, right| left.0.cmp(&right.0));
    let mut hasher = Sha256::new();
    for (relative, bytes) in files {
        hasher.update(relative.as_bytes());
        hasher.update([0u8]);
        hasher.update(bytes.len().to_string().as_bytes());
        hasher.update([0u8]);
        hasher.update(sha_hex(&bytes).as_bytes());
        hasher.update([b'\n']);
    }
    format!(
        "sha256:{}",
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    )
}

fn write_task(dir: &Path, value: &Value) -> PathBuf {
    let path = dir.join("task.json");
    fs::write(&path, to_bytes(value)).expect("write task.json");
    path
}

#[test]
fn accepts_valid_task_shape() {
    let value = valid_json(&digest_pattern('b'));
    assert_eq!(validate_value(&value), Ok(()));
    assert_eq!(
        parse_value(&value).map(|record| record.task_id),
        Ok("shipping-threshold".to_string())
    );
}

#[test]
fn rejects_missing_required_field() {
    assert_schema_violation(&without(&valid_json(&digest_pattern('b')), "budgets"));
    assert_schema_violation(&without(
        &valid_json(&digest_pattern('b')),
        "expectedChecks",
    ));
    assert_schema_violation(&without(&valid_json(&digest_pattern('b')), "baseline"));
}

#[test]
fn rejects_unknown_fields() {
    let mut value = valid_json(&digest_pattern('b'));
    value["extra"] = json!(1);
    assert_schema_violation(&value);

    let mut nested = valid_json(&digest_pattern('b'));
    nested["image"]["tlsVerify"] = json!(true);
    assert_schema_violation(&nested);
}

#[test]
fn rejects_malformed_json() {
    for broken in [&b"{"[..], &b"not json"[..], &b"{\"schemaVersion\": }"[..]] {
        assert_eq!(
            task::parse_task(broken)
                .err()
                .map(|error| (error.stage, error.code)),
            Some((Stage::TaskInput, Some(ErrorCode::TaskParse)))
        );
    }
}

#[test]
fn rejects_wrong_schema_version() {
    for version in [0, 2] {
        let mut value = valid_json(&digest_pattern('b'));
        value["schemaVersion"] = json!(version);
        assert_schema_violation(&value);
    }
}

#[test]
fn rejects_invalid_task_version() {
    for version in ["1.0", "1.0.0.0", "v1.0.0", "", "1.0.x"] {
        let mut value = valid_json(&digest_pattern('b'));
        value["taskVersion"] = json!(version);
        assert_schema_violation(&value);
    }
}

#[test]
fn rejects_invalid_baseline_commit() {
    for commit in [
        COMMIT.to_uppercase(),
        COMMIT[..39].to_string(),
        format!("{COMMIT}0"),
        "z".repeat(40),
    ] {
        let mut value = valid_json(&digest_pattern('b'));
        value["baseline"]["commit"] = json!(commit);
        assert_schema_violation(&value);
    }
}

#[test]
fn rejects_invalid_image_digest() {
    for digest in [
        format!("sha256:{}", "a".repeat(63)),
        format!("sha256:{}", "A".repeat(64)),
        "a".repeat(64),
        format!("sha512:{}", "a".repeat(64)),
    ] {
        let mut value = valid_json(&digest_pattern('b'));
        value["image"]["digest"] = json!(digest);
        assert_schema_violation(&value);
    }
}

#[test]
fn rejects_wrong_image_platform() {
    for platform in ["linux/arm64", "linux/amd64 ", "LINUX/AMD64", ""] {
        let mut value = valid_json(&digest_pattern('b'));
        value["image"]["platform"] = json!(platform);
        assert_schema_violation(&value);
    }
}

#[test]
fn rejects_empty_required_strings() {
    let pointers = [
        "/taskId",
        "/problemStatement",
        "/baseline/repository",
        "/image/reference",
        "/grading/materialsDir",
    ];
    for pointer in pointers {
        let mut value = valid_json(&digest_pattern('b'));
        let target = value.pointer_mut(pointer).expect("field exists");
        *target = json!("");
        assert_schema_violation(&value);
    }
}

#[test]
fn rejects_invalid_expected_checks() {
    let mut empty = valid_json(&digest_pattern('b'));
    empty["expectedChecks"] = json!([]);
    assert_schema_violation(&empty);

    let mut duplicate_id = valid_json(&digest_pattern('b'));
    duplicate_id["expectedChecks"][1]["id"] = json!("goal-5000");
    assert_schema_violation(&duplicate_id);

    let mut duplicate_entry = valid_json(&digest_pattern('b'));
    let entry = duplicate_entry["expectedChecks"][0].clone();
    duplicate_entry["expectedChecks"][1] = entry;
    assert_schema_violation(&duplicate_entry);

    for id in ["Goal-5000", "-goal", "goal_5000", "", "goal 5000"] {
        let mut value = valid_json(&digest_pattern('b'));
        value["expectedChecks"][0]["id"] = json!(id);
        assert_schema_violation(&value);
    }

    for kind in ["smoke", "Goal", ""] {
        let mut value = valid_json(&digest_pattern('b'));
        value["expectedChecks"][0]["kind"] = json!(kind);
        assert_schema_violation(&value);
    }

    let mut empty_description = valid_json(&digest_pattern('b'));
    empty_description["expectedChecks"][0]["description"] = json!("");
    assert_schema_violation(&empty_description);
}

#[test]
fn rejects_invalid_allowed_paths() {
    let mut empty = valid_json(&digest_pattern('b'));
    empty["allowedPaths"] = json!([]);
    assert_schema_violation(&empty);

    for path in [
        "",
        "/src/shipping.py",
        "../src/x.py",
        "src/../x.py",
        "src/..",
    ] {
        let mut value = valid_json(&digest_pattern('b'));
        value["allowedPaths"] = json!([path]);
        assert_schema_violation(&value);
    }
}

#[test]
fn rejects_relative_container_paths() {
    let mut workspace = valid_json(&digest_pattern('b'));
    workspace["grading"]["workspace"] = json!("workspace");
    assert_schema_violation(&workspace);

    let mut worktree = valid_json(&digest_pattern('b'));
    worktree["grading"]["worktree"] = json!("repo");
    assert_schema_violation(&worktree);

    let mut results = valid_json(&digest_pattern('b'));
    results["grading"]["resultsPath"] = json!("results.jsonl");
    assert_schema_violation(&results);
}

#[test]
fn rejects_worktree_outside_workspace() {
    let mut value = valid_json(&digest_pattern('b'));
    value["grading"]["worktree"] = json!("/repo");
    assert_schema_violation(&value);
}

#[test]
fn rejects_results_path_inside_worktree() {
    let mut value = valid_json(&digest_pattern('b'));
    value["grading"]["resultsPath"] = json!("/workspace/repo/results.jsonl");
    assert_schema_violation(&value);

    let mut exact = valid_json(&digest_pattern('b'));
    exact["grading"]["resultsPath"] = json!("/workspace/repo");
    assert_schema_violation(&exact);
}

#[test]
fn rejects_entrypoint_without_exactly_one_placeholder() {
    let mut missing = valid_json(&digest_pattern('b'));
    missing["grading"]["entrypoint"] = json!(["python3", "/grading/run_checks.py"]);
    assert_schema_violation(&missing);

    let mut repeated = valid_json(&digest_pattern('b'));
    repeated["grading"]["entrypoint"] = json!(["python3", "{results}", "{results}"]);
    assert_schema_violation(&repeated);

    let mut embedded = valid_json(&digest_pattern('b'));
    embedded["grading"]["entrypoint"] = json!(["python3", "--out={results}"]);
    assert_schema_violation(&embedded);
}

#[test]
fn rejects_empty_entrypoint_or_executable() {
    let mut empty = valid_json(&digest_pattern('b'));
    empty["grading"]["entrypoint"] = json!([]);
    assert_schema_violation(&empty);

    let mut empty_program = valid_json(&digest_pattern('b'));
    empty_program["grading"]["entrypoint"] = json!(["", "{results}"]);
    assert_schema_violation(&empty_program);
}

#[test]
fn rejects_non_positive_timeouts_and_budgets() {
    let mut grading = valid_json(&digest_pattern('b'));
    grading["timeouts"]["gradingSeconds"] = json!(0);
    assert_schema_violation(&grading);

    let mut agent = valid_json(&digest_pattern('b'));
    agent["budgets"]["agentWallClockSeconds"] = json!(0);
    assert_schema_violation(&agent);

    let mut requests = valid_json(&digest_pattern('b'));
    requests["budgets"]["maxModelRequests"] = json!(0);
    assert_schema_violation(&requests);
}

#[test]
fn resolves_relative_paths_against_task_directory() {
    let temp = TempDir::new().expect("tempdir");
    let base = temp.path().to_path_buf();
    let task_file = base.join("task.json");
    let record = parse_value(&valid_json(&digest_pattern('b'))).expect("valid task shape");

    let expected = ResolvedTaskPaths {
        task_file: task_file.clone(),
        base_dir: base.clone(),
        problem_statement: base.join("problem.md"),
        repository: base.join("repo-src"),
        materials_dir: base.join("grading"),
    };
    assert_eq!(record.resolve_paths(&task_file).ok(), Some(expected));
}

#[test]
fn resolves_relative_input_anchor_to_absolute() {
    let record = parse_value(&valid_json(&digest_pattern('b'))).expect("valid task shape");
    let paths = record.resolve_paths(Path::new("relative/task.json")).ok();
    assert_eq!(
        paths.as_ref().map(|paths| paths.task_file.is_absolute()),
        Some(true),
        "task_file must be absolute"
    );
    assert_eq!(
        paths.as_ref().map(|paths| paths.base_dir.is_absolute()),
        Some(true),
        "base_dir must be absolute"
    );

    let mut absolute_repository = valid_json(&digest_pattern('b'));
    let repository = std::env::temp_dir().join("repo-src");
    absolute_repository["baseline"]["repository"] = json!(repository.to_string_lossy());
    let record = parse_value(&absolute_repository).expect("valid task shape");
    let paths = record
        .resolve_paths(&std::env::temp_dir().join("task.json"))
        .ok();
    assert_eq!(
        paths.map(|paths| paths.repository),
        Some(repository),
        "absolute repository must be preserved"
    );
}

#[test]
fn task_source_uses_absolute_paths_and_file_bytes_digest() {
    let temp = TempDir::new().expect("tempdir");
    let value = valid_json(&digest_pattern('b'));
    let task_file = write_task(temp.path(), &value);
    let bytes = fs::read(&task_file).expect("read task bytes");
    let record = parse_value(&value).expect("valid task shape");

    let source = record.task_source(&task_file).ok();
    assert_eq!(
        source
            .as_ref()
            .map(|source| Path::new(&source.file).is_absolute()),
        Some(true),
        "file must be absolute"
    );
    assert_eq!(
        source
            .as_ref()
            .map(|source| Path::new(&source.base_dir).is_absolute()),
        Some(true),
        "baseDir must be absolute"
    );
    assert_eq!(
        source.and_then(|source| source.digest),
        Some(format!("sha256:{}", sha_hex(&bytes))),
        "digest must cover the task file bytes"
    );
}

#[test]
fn load_task_reads_parses_and_anchors() {
    let temp = TempDir::new().expect("tempdir");
    let materials = temp.path().join("grading");
    fs::create_dir_all(&materials).expect("materials dir");
    fs::write(materials.join("run_checks.py"), b"print('ok')\n").expect("grading script");
    let tests_digest = materials_digest_of(&materials);
    let value = valid_json(&tests_digest);
    let task_file = write_task(temp.path(), &value);
    let bytes = fs::read(&task_file).expect("read task bytes");

    let loaded = task::load_task(&task_file).ok();
    assert_eq!(
        loaded.as_ref().map(|loaded| loaded.task.task_id.as_str()),
        Some("shipping-threshold"),
        "load_task must succeed for a valid task"
    );
    assert_eq!(
        loaded
            .as_ref()
            .map(|loaded| loaded.paths.materials_dir.clone()),
        Some(materials)
    );
    assert_eq!(
        loaded.and_then(|loaded| loaded.source.digest),
        Some(format!("sha256:{}", sha_hex(&bytes)))
    );
}

#[test]
fn loaded_task_keeps_the_bytes_it_parsed_and_digested() {
    let temp = TempDir::new().expect("tempdir");
    let materials = temp.path().join("grading");
    fs::create_dir_all(&materials).expect("materials dir");
    fs::write(materials.join("run_checks.py"), b"print('ok')\n").expect("grading script");
    let tests_digest = materials_digest_of(&materials);
    let value = valid_json(&tests_digest);
    let task_file = write_task(temp.path(), &value);
    let bytes = fs::read(&task_file).expect("read task bytes");

    let loaded = task::load_task(&task_file).expect("valid task");
    assert_eq!(
        loaded.raw_bytes, bytes,
        "load_task must keep the bytes it parsed"
    );
    assert_eq!(
        loaded.source.digest,
        Some(format!("sha256:{}", sha_hex(&loaded.raw_bytes))),
        "taskSource.digest must cover the retained bytes"
    );

    fs::write(&task_file, b"{\"taskId\":\"rewritten\"}\n").expect("rewrite task file");
    assert_eq!(
        loaded.raw_bytes, bytes,
        "a later rewrite must not change the loaded bytes"
    );
}

#[test]
fn load_task_reports_unreadable_file() {
    let temp = TempDir::new().expect("tempdir");
    assert_eq!(
        task::load_task(&temp.path().join("missing.json"))
            .err()
            .map(|error| (error.stage, error.code)),
        Some((Stage::TaskInput, Some(ErrorCode::TaskUnreadable)))
    );
}

#[test]
fn verify_files_accepts_matching_materials_digest() {
    let temp = TempDir::new().expect("tempdir");
    let materials = temp.path().join("grading");
    fs::create_dir_all(&materials).expect("materials dir");
    fs::write(materials.join("run_checks.py"), b"print('ok')\n").expect("grading script");
    let tests_digest = materials_digest_of(&materials);
    let value = valid_json(&tests_digest);
    let task_file = write_task(temp.path(), &value);
    let record = parse_value(&value).expect("valid task shape");

    assert_eq!(
        record
            .verify_files(&task_file)
            .ok()
            .map(|paths| paths.materials_dir),
        Some(materials)
    );
}

#[test]
fn verify_files_rejects_digest_mismatch() {
    let temp = TempDir::new().expect("tempdir");
    let materials = temp.path().join("grading");
    fs::create_dir_all(&materials).expect("materials dir");
    fs::write(materials.join("run_checks.py"), b"print('tampered')\n").expect("grading script");
    let value = valid_json(&digest_pattern('c'));
    let task_file = write_task(temp.path(), &value);
    let record = parse_value(&value).expect("valid task shape");

    assert_eq!(
        record
            .verify_files(&task_file)
            .err()
            .map(|error| (error.stage, error.code)),
        Some((Stage::TaskInput, Some(ErrorCode::TestsDigestMismatch)))
    );
}

#[test]
fn verify_files_rejects_missing_materials() {
    let temp = TempDir::new().expect("tempdir");
    let value = valid_json(&digest_pattern('b'));
    let task_file = write_task(temp.path(), &value);
    let record = parse_value(&value).expect("valid task shape");

    assert_eq!(
        record
            .verify_files(&task_file)
            .err()
            .map(|error| (error.stage, error.code)),
        Some((Stage::TaskInput, Some(ErrorCode::MaterialsMissing)))
    );
}

fn init_repo(dir: &Path) {
    fs::create_dir_all(dir).expect("repository directory");
    let output = std::process::Command::new("git")
        .current_dir(dir)
        .args(["init", "-q"])
        .output()
        .expect("spawn git init");
    assert!(
        output.status.success(),
        "git init failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn anchor_error(
    value: &Result<ResolvedTaskPaths, StageError>,
) -> Option<(Stage, Option<ErrorCode>)> {
    value.as_ref().err().map(|error| (error.stage, error.code))
}

#[test]
fn verify_anchors_require_a_problem_statement_and_a_git_work_tree() {
    let temp = TempDir::new().expect("tempdir");
    let base = temp.path();
    let value = valid_json(&digest_pattern('b'));
    let task_file = write_task(base, &value);
    let record = parse_value(&value).expect("valid task shape");
    let anchor_invalid = Some((Stage::TaskInput, Some(ErrorCode::AnchorInvalid)));

    assert_eq!(
        anchor_error(&record.verify_anchors(&task_file)),
        anchor_invalid,
        "a missing problem statement is an invalid anchor"
    );
    fs::create_dir(base.join("problem.md")).expect("blocking directory");
    assert_eq!(
        anchor_error(&record.verify_anchors(&task_file)),
        anchor_invalid,
        "a problem statement that is not a regular file is an invalid anchor"
    );
    fs::remove_dir(base.join("problem.md")).expect("remove blocking directory");
    fs::write(base.join("problem.md"), "# Problem\n").expect("problem statement");

    assert_eq!(
        anchor_error(&record.verify_anchors(&task_file)),
        anchor_invalid,
        "a missing baseline repository is an invalid anchor"
    );
    fs::create_dir(base.join("repo-src")).expect("plain directory");
    assert_eq!(
        anchor_error(&record.verify_anchors(&task_file)),
        anchor_invalid,
        "a directory that is not a Git work tree is an invalid anchor"
    );

    init_repo(&base.join("repo-src"));
    assert_eq!(
        record
            .verify_anchors(&task_file)
            .map(|paths| paths.repository),
        Ok(base.join("repo-src")),
        "a Git work tree root is a valid anchor"
    );
}
