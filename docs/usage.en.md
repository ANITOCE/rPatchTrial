# Usage

[中文](usage.md)

This document covers the four entry points of `rpatchtrial`: Phase 02 `run`, plus the Phase 01 `grade`, `regrade` and `task validate`, including arguments, behavior, exit codes, error codes and grade-record fields. Desensitized record samples are available at [`examples/run-record.sample.json`](../examples/run-record.sample.json) and [`examples/grade-record.sample.json`](../examples/grade-record.sample.json); the task, calibration patches and failure fixtures are described in [`tasks/shipping-threshold/README.en.md`](../tasks/shipping-threshold/README.en.md).

## 1. Prerequisites

- Windows 10/11, Rust `1.96.0` (`stable-x86_64-pc-windows-msvc`), Git `2.42` or newer.
- Docker Desktop is running and `docker context show` returns `desktop-linux`.
- The grading image `rust:1.91.1@sha256:867f1d1162913c401378a8504fb17fe2032c760dc316448766f150a130204aad` exists locally. Grading uses `--pull=never`; a missing image fails with `environment`/`image-unavailable` and is never pulled silently.

```powershell
docker context show
docker image inspect rust:1.91.1@sha256:867f1d1162913c401378a8504fb17fe2032c760dc316448766f150a130204aad --format '{{.Id}} {{.Os}}/{{.Architecture}}'
```

Expected output is `desktop-linux` and `sha256:867f… linux/amd64`.

All path arguments resolve against the current working directory; relative paths inside a task file resolve against the task file's directory.

## 2. Quick start

```powershell
cargo build
pwsh -File scripts/build-sample-repo.ps1
$task = "tasks/shipping-threshold/task.json"
cargo run -- task validate --task $task
cargo run -- grade --task $task --baseline
cargo run -- grade --task $task --candidate tasks/shipping-threshold/patches/reference.patch
```

`build-sample-repo.ps1` rebuilds the deterministic sample repository under `target/sample-repos/shipping-threshold` and checks it against the baseline commit recorded in `task.json`. The unmodified baseline exits `1` (`goal-5000` fails); the reference patch exits `0`. A rebuild replaces the whole history at that path: when the existing repository's `HEAD` differs from the recorded baseline the script refuses unless `-Force` is passed, so records bound to a superseded baseline are not silently treated as regradable and report `regrade-input`/`baseline-missing` instead.

## 3. `rpatchtrial task validate`

```text
rpatchtrial task validate --task <task.json> [--json]
```

Validates task structure, the problem-statement and baseline-repository anchors, baseline commit resolvability, image presence and platform, and the grading materials digest. The problem statement must be an existing regular file and the baseline repository must be the root of an existing local Git repository (a work-tree root or a bare repository); otherwise the result is `task-input`/`anchor-invalid`. Exits `0` on success and `2` on failure; it neither creates containers nor writes records.

`--json` success output:

```json
{
  "valid": true,
  "taskId": "shipping-threshold",
  "taskVersion": "1.0.0",
  "baselineCommit": "<40-hex-sha>",
  "image": { "reference": "rust:1.91.1", "digest": "sha256:...", "platform": "linux/amd64" },
  "testsDigest": "sha256:...",
  "expectedChecks": ["goal-5000", "regression-4999", "regression-5001"]
}
```

Failure output:

```json
{ "valid": false, "stage": "task-input", "code": "task-parse", "error": "<message>" }
```

## 4. `rpatchtrial grade`

```text
rpatchtrial grade --task <task.json> (--candidate <patch-file> | --baseline)
                  [--records-dir <dir>] [--timeout <seconds>] [--json]
```

| Argument | Required | Description |
| --- | --- | --- |
| `--task` | yes | Task record file. |
| `--candidate` | one of two | Candidate patch file; empty or whitespace-only content is equivalent to `--baseline`. |
| `--baseline` | one of two | Grade without a patch, for baseline calibration. |
| `--records-dir` | no | Records root; defaults to `runs` under the current directory. |
| `--timeout` | no | Overrides the task grading timeout in positive whole seconds. |
| `--json` | no | Prints exactly one `GradeRecord` JSON document on stdout. |

Behavior:

1. Parse and validate the task input, including the problem-statement and baseline-repository anchors (an unusable anchor is `task-input`/`anchor-invalid`); failure exits `2` and records `task-input` (`task` and `checks` are empty when the task cannot be parsed).
2. Validate that the baseline commit exists and is referenced, clone the `git bundle --all` on the host and prove the fixed commit checks out (a commit the bundle cannot carry is `task-input`/`baseline-unreachable`), copy the grading materials into a staging directory and verify the digest of that copy, then check the image digest and platform; all of this happens before any container exists, and failure exits `2` with `task-input` or `environment`.
3. Check the patch scope; declared paths outside `allowedPaths` exit `1` and record `patch-scope` (`outcome=failed`, no checks executed). The candidate patch is then applied to the host bundle clone and the actually changed paths (including untracked and ignored new files) are checked with `git status`; a remaining out-of-scope path is `patch-scope`/`path-not-allowed` before a container exists. A patch the host cannot apply is not decided there and stays with the container as `patch-apply`. After the container applies the patch the worktree is checked once more; if the container contradicts the host verdict (an out-of-scope path appears) the record is `internal`/`internal` with the real container facts and cleanup result.
4. Start the container with `--pull=never --platform linux/amd64` (10-second deadline) and probe `/workspace/.ready` and write access as the task user (10-second deadline).
5. Copy the staged inputs into two disjoint roots: the baseline bundle and candidate patch go to `/inputs`, the `/grading` materials go to `/grading`, so a materials entry that shares a name with a transport artifact cannot overwrite bytes whose digest was already verified (30-second deadline). Then remove write permission recursively as root (`chmod -R a-w`) and verify as the task user, for both roots, that writes are rejected and no path inside them is writable (10-second deadline). A probe whose own tools fail (missing root or a missing/failing `find` or `touch`) is `environment`/`materials-not-readonly` and never counts as a pass. The task, candidate and materials digests all describe the bytes that are copied.
6. Clone the bundle inside the container, check out the fixed commit and verify `git rev-parse HEAD`; `environment.baselineSha` is written only when the resolved SHA matches.
7. Apply the patch; a patch that cannot apply exits `1` and records `patch-apply` (`outcome=failed`, no checks executed).
8. Substitute `grading.resultsPath` for `{results}` in `entrypoint`, run the grading command and read results from the same path. The grading entrypoint must exit `0`; a non-zero exit exits `2` with `grading-incomplete`/`entrypoint-nonzero` even when complete results exist, keeping the raw results but producing no candidate verdict.
9. Exit `0` when every check ran and passed; exit `1` when every check ran and at least one failed.
10. Regardless of the result, remove the container (10-second deadline) and write a new record. Cleanup failures or timeouts only append to `warnings` and `cleanup` without changing the main stage; when a required evidence artifact (the task snapshot, the candidate patch snapshot or the per-check results) cannot be written, the command exits `70` and emits no `record.json`; failed `stdout.log`/`stderr.log` writes only append warnings. An unwritable record also exits `70`.

The human-readable summary goes to stdout and diagnostics go to stderr. After writing a record, `grade` prints at least:

```text
record: runs/20260101T000000Z-shipping-threshold-abc123
task: shipping-threshold 1.0.0
baseline: <40-hex-sha> (checked out <40-hex-sha>)
image: <reference>@<digest> (<platform>, <image-id>)
container: <container-id>
candidate: patch <file> sha256:<...> | baseline
checks:
  goal-5000          pass
  regression-4999    fail
  regression-5001    pass
outcome: failed
```

On a stage error the summary shows `outcome: error` plus `stage: <stage>`, `code: <code>` and `error: <message>`. An unparsed task shows `task: unknown` and `checks: (none)`; a parsed task with unexecuted checks shows `not-run` per check. Patch-stage failures show `outcome: failed`, `stage: patch-scope|patch-apply` and the matching `code`; they never appear as `error`.

A records directory uses an exclusive lock; on conflict the later process writes an empty-score `internal`/`record-lock-conflict` record (`task` and `candidate` may be null, `checks` empty, cleanup not attempted) and exits `2`; it exits `70` only when that record cannot be written.

## 5. `rpatchtrial regrade`

```text
rpatchtrial regrade --record <record-dir>
                    --expect-baseline <sha> --expect-image <sha256>
                    --expect-tests <sha256> [--records-dir <dir>]
                    [--timeout <seconds>] [--json]
```

| Argument | Required | Description |
| --- | --- | --- |
| `--record` | yes | Canonical directory `<records-dir>/<recordId>` of the original record; it must contain `record.json`, `task.json` and the candidate snapshot. |
| `--expect-baseline` | yes | Operator-provided original commit; must match the record. |
| `--expect-image` | yes | Operator-provided image digest; must match the record. |
| `--expect-tests` | yes | Operator-provided grading materials digest; must match the record. |
| `--records-dir` | no | Records root for the new record; defaults to `runs` under the current directory. |
| `--timeout` | no | Overrides the grading timeout from the original task snapshot. |
| `--json` | no | Prints exactly one new `GradeRecord` JSON document on stdout. |

All three `--expect-*` arguments are required; a missing or empty value is a usage error and exits `64` without creating a record.

Regrade validates in this order:

1. `record.json` parses, `schemaVersion=1`, `kind` is `grade`/`regrade`, and `recordId` matches the directory leaf name.
2. `taskSource` is non-null, `file`/`baseDir` are absolute and `baseDir` exists; relative paths in the task snapshot resolve against `baseDir`.
3. The record directory's `task.json` exists, its byte digest equals `taskSource.digest`, and it parses.
4. The task snapshot's `taskId`, `taskVersion`, `baselineCommit`, `imageDigest`, `imagePlatform` and `testsDigest` match `record.json`'s `task` exactly.
5. The candidate snapshot matches the record: for `kind=patch`, `candidate.patch` exists with the same size and SHA-256; for `kind=baseline`, no patch file exists.
6. The three operator expectations are compared one by one.

Any failure in steps 1–6 exits `2` with `regrade-input` (and the matching `error.code`) and creates no container. Fixed-input checks (baseline commit resolvable and referenced, image and platform available, materials copied into a staging directory with a matching digest) also record `regrade-input` when they fail; only an unavailable Docker daemon records `environment`/`docker-unavailable`.

When validation passes, the saved task and candidate are graded again and a new record is written: `kind` is `regrade`, `parentRecordId` points at the original `recordId`, and `taskSource`, the task snapshot and the candidate snapshot are copied. The digest- and size-checked `task.json` and candidate patch bytes are exactly the bytes written to the new record and copied into the container; the materials are staged and digest-checked the same way. The original record is untouched and the new record can itself be regraded. Candidate or `taskSource` metadata in the original record that the record Schema rejects (for example `kind=patch` without a file name, size or digest) is never copied verbatim: the regrade reports it as a missing or mismatching input (`candidate-missing`/`candidate-mismatch`) and stores the unusable field as null in the new record.

`artifacts.dir` resolves relative to the record directory; `"."` means the record directory itself. `--record` only accepts the canonical path `<records-dir>/<recordId>`; `artifacts.dir` must not be passed directly.

## 6. Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Grading completed and the candidate passed (`passed`). |
| `1` | Grading completed and the candidate failed (`failed`, including `patch-scope`, `patch-apply` and failing checks). |
| `2` | Stage error with no candidate verdict (`error`, including task input, environment, timeout, incomplete checks, regrade input and internal errors). |
| `64` | Command-line usage error, missing or empty arguments (including missing regrade expectations). |
| `70` | Fatal error such as an unwritable record; no valid record exists and stderr must explain. |

## 7. Error codes

| Stage | Codes (`error.code`) |
| --- | --- |
| `task-input` | `task-parse`, `task-schema`, `task-unreadable`, `baseline-missing`, `baseline-unreachable`, `image-missing`, `image-platform-mismatch`, `tests-digest-mismatch`, `materials-missing`, `anchor-invalid` |
| `patch-scope` | `path-not-allowed` |
| `patch-apply` | `patch-apply-failed` |
| `environment` | `docker-unavailable`, `image-unavailable`, `image-platform-mismatch`, `container-start-failed`, `readiness-timeout`, `materials-not-readonly`, `materials-copy-failed`, `baseline-checkout-mismatch` |
| `grading-timeout` | `timeout` |
| `grading-incomplete` | `missing-check`, `duplicate-check`, `unknown-check`, `check-order-mismatch`, `malformed-result`, `result-read-timeout`, `entrypoint-nonzero` |
| `regrade-input` | `record-unreadable`, `record-id-mismatch`, `task-source-missing`, `snapshot-missing`, `snapshot-digest-mismatch`, `snapshot-mismatch`, `candidate-missing`, `candidate-mismatch`, `expectation-mismatch`, `baseline-missing`, `baseline-unreachable`, `image-missing`, `image-platform-mismatch`, `tests-digest-mismatch`, `path-unresolved` |
| `internal` | `record-lock-conflict`, `internal` |

`patch-scope` and `patch-apply` are candidate failures: `outcome=failed`, exit code `1`, all checks unexecuted, and not stage errors. Every other stage is a stage error: `outcome=error`, exit code `2`, and no candidate verdict; `grading-incomplete` may keep some or all executed results.

## 8. Grade records

### 8.1 Directory layout

Every grade or regrade creates a new directory `<records-dir>/<recordId>`. A normal record contains:

| File | Description |
| --- | --- |
| `record.json` | The grade record itself. |
| `task.json` | Byte snapshot of the task file used for grading. |
| `candidate.patch` | Candidate patch snapshot; absent when `kind=baseline`. |
| `results.jsonl` | Per-check results written by the grading entrypoint; absent when checks did not run. |
| `stdout.log` | Grading entrypoint stdout. |
| `stderr.log` | Grading entrypoint stderr. |

`recordId` is a UTC timestamp, the task ID and six hex digits; an unparsed task uses `unknown` as the task ID.

`task.json` (when the task parsed), `candidate.patch` (when `kind=patch`) and `results.jsonl` (when per-check results were captured) are required evidence artifacts: if any of them cannot be written the command exits `70` and no `record.json` is emitted. `stdout.log` and `stderr.log` are optional; failed writes only append to `warnings`, and `artifacts` only names files that were actually written.

### 8.2 Fields

| Field | Description |
| --- | --- |
| `schemaVersion` | Always `1`. |
| `recordId` | Record directory name. |
| `kind` | `grade` or `regrade`. |
| `createdAt` | RFC 3339 UTC timestamp. |
| `taskSource` | `{file, baseDir, digest}`: absolute task file and base-directory paths plus the `sha256:` digest of the task file bytes; null when unreadable. |
| `task` | Task identity snapshot `{taskId, taskVersion, baselineCommit, imageReference, imageDigest, imagePlatform, testsDigest}`; null when the task was not parsed. |
| `candidate` | `{kind, fileName, sha256, bytes}`; the last three are null for `kind=baseline`. |
| `outcome` | `passed`, `failed` or `error`. |
| `stage` | Stage of a candidate failure or stage error; null when passed or when failing on checks. |
| `checks` | Per-check results `{id, kind, executed, status, detail}` in `expectedChecks` order; `status=null` when unexecuted. |
| `error` | `{stage, code, message}`; present together with a stage error. |
| `timing` | `{startedAt, finishedAt, durationMs}`. |
| `environment` | `{hostOs, dockerContext, dockerServerVersion, imageId, imagePlatform, baselineSha, containerId}`; null fields when not queried or not checked out. |
| `config` | `{timeoutSeconds}`: the effective grading timeout; null when the task was not parsed. |
| `cleanup` | `{attempted, containerRemoved, message}`; `attempted=true` requires a boolean `containerRemoved`, and `containerRemoved=false` requires at least one `warnings` entry. |
| `artifacts` | `{dir, patch, results, stdout, stderr}`: names relative to the record directory, with `dir="."` meaning the record directory itself. |
| `warnings` | Non-main-stage warnings such as cleanup failures; empty when none. |
| `parentRecordId` | Original record for a regrade; null for `grade`. |

## 9. Sample and validation

[`examples/grade-record.sample.json`](../examples/grade-record.sample.json) is a passing reference-patch grade record. The sample is desensitized: `recordId`, timestamps, paths and the container ID are fixed placeholders, while image, commit, digests and per-check results keep their real values. It contains no credentials or authorization headers.

Structural record rules are enforced by JSON Schema; the CLI cross-checks the count, IDs, order and kind of `checks` against the task snapshot's `expectedChecks`, plus the task-snapshot and candidate-snapshot digests and sizes, during grading and regrade.

## 10. `rpatchtrial run` (Phase 02)

```text
rpatchtrial run --task <task.json> --config <run-config.json>
                [--records-dir <dir>] [--model-script <script.json>] [--json]
```

| Argument | Required | Description |
| --- | --- | --- |
| `--task` | yes | Fixed task record. |
| `--config` | yes | Run configuration; see [`run-config.schema.json`](../specs/002-agent-run-loop/contracts/run-config.schema.json). |
| `--records-dir` | no | Records root, default `runs`; run records, grade records and `.run.lock` live here. |
| `--model-script` | no | Deterministic scripted model; no API key is needed. |
| `--json` | no | Prints exactly one `RunRecord` JSON document on stdout. |

`run` creates a networkless, non-root, `--cap-drop ALL` execution container at `/workspace/repo`, checks out the fixed baseline, and exposes exactly five tools: `read_file`, `write_file`, `delete_file`, `run_tests` and `commit`. The development-test command is fixed by configuration and cannot be overridden by the model. `commit.paths` accepts exactly **one literal file path**; the candidate is the Git diff of the last confirmed commit against the fixed baseline, and uncommitted changes never enter it.

End reasons and exit codes:

| End reason | Candidate | Grading | Exit code |
| --- | --- | --- | --- |
| `submitted` | required | required | grading `passed`→`0`, `failed`→`1`, `error`→`2` |
| `budget-exhausted` | optional | required with a candidate | grading when present, otherwise `3` |
| `ended-without-candidate` | none | none | `3` |
| `input-failure` | none | none | `2` |
| `tool-environment-failure` | optional | required with a candidate | grading when present, otherwise `2` |
| `model-service-error` | optional | required with a candidate | grading when present, otherwise `2` |
| `internal-error` | optional | required with a candidate | grading when present, otherwise `2` |

Usage and configuration errors write no record and exit `64`; an unwritable run or grade record exits `70`. `usage.exhausted` is `requests` or `wall-clock`; an attempt whose remaining time equals the cap is budget exhaustion. Every HTTP attempt is recorded in `requests[]`: `turn` is the conversation turn, retries share the turn and the same `inputDigest`/`feedback`, and `feedback[]` is the full tool history carried by that attempt. Validation recomputes `feedbackDigest` from `tools[].output`. `tools[].output` holds **the tool result text that was sent to the model**, a compact JSON object `{"ok","output","truncated","errorCode","exitCode"?,"commitSha"?}` (`commitSha` appears only for a confirmed commit and never counts against the output limit) — status travels with the payload, so a silent success and a silent failure differ in the body itself; structured facts such as `commitSha` still come from the record fields and are never parsed out of that text. `usage.wallClockMs` measures the tool loop only and stays `0` when the loop never ran.

Run directory:

| File | Description |
| --- | --- |
| `run.json` | Run record: task/config snapshots, `usage`, `endReason`, `submission`, `candidate`, `requests`, `tools`, `environment`, `grading`, `error`, `cleanup`, `timing`, `artifacts`, `warnings`. |
| `task.json` / `task.anchored.json` | Original task bytes and the three-absolute-anchor version. |
| `config.json` | Resolved run configuration without credentials. |
| `candidate.patch` | Git diff when a candidate exists. |

Scripted `steps` are consumed once per HTTP attempt and support `content`, `toolCalls`, `error`, `delayMs` and structured `match` (`lastToolOk`, `lastToolErrorCode`, `lastToolExitCode`, `lastToolOutputContains`). See [`tasks/shipping-threshold/run-config.example.json`](../tasks/shipping-threshold/run-config.example.json) and [`fixtures/agent-scripts/`](../tasks/shipping-threshold/fixtures/agent-scripts/).

### 10.1 Regrade and recovery

When `grading.regradable=true`, regrade the exact record named by `grading.recordId`; never select by directory time:

```powershell
rpatchtrial regrade --record runs/<gradeRecordId> `
  --expect-baseline <sha> --expect-image <sha256> --expect-tests <sha256>
```

When `regradable=false` (including a grade lock-conflict record), regrade with the run directory's anchored task and frozen candidate. Before doing so, MUST verify that `task.json` bytes match `taskSource.digest`, that the anchors match field by field, and that the candidate size and digest match:

```powershell
rpatchtrial grade --task runs/<runId>/task.anchored.json `
  --candidate runs/<runId>/candidate.patch --records-dir runs
```

That command creates a new independent grade record without a parent reference. The chosen path must match `grading.regradableReason` in `run.json`; see [`examples/run-record.sample.json`](../examples/run-record.sample.json).

### 10.2 Concurrency, cleanup and credentials

- `.run.lock` serializes runs sharing a records root. A later run writes an `input-failure`/`internal`/`record-lock-conflict` record before doing any work (zero requests, zero tools, no container) and exits `2`. Grading keeps the Phase 01 `.lock`; it is a different file.
- The execution container is removed before grading. `cleanup.verified=true` only when `docker inspect` explicitly reports it missing. `verified` and `containerRemoved` are true together; an unverified cleanup only adds a warning and never changes the end reason or grading verdict.
- Tool timeouts are proven by the wrapper watchdog marker plus a same-user process-group probe. Only stdout `LIVE 0` counts as stopped; any read failure or live process ends the run as "stop unconfirmed".
- Credentials only come from the environment variable named by `config.model.apiKeyEnv`; records, logs, stdout and stderr never contain the value.
