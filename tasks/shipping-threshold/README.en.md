# Task: free shipping threshold (shipping-threshold)

[中文](README.md)

`shipping-threshold` is the fixed Phase 01 task. `task.json` pins the problem statement, baseline commit, grading image, grading materials digest, expected checks, allowed paths and timeouts; candidates enter grading only as Git patches against the baseline, and the grading side recreates the worktree from the fixed commit. The problem statement itself is in [problem.md](problem.md).

## 1. Problem

`shipping.py` computes the shipping fee of a cart in cents. The business rule is: a subtotal of `5000` cents or more ships free; anything below the threshold pays the standard `800` cent fee.

The baseline implementation tests `subtotal_cents > FREE_SHIPPING_THRESHOLD_CENTS`, so a subtotal of exactly `5000` cents is still charged `800`. `repo-src/test_shipping.py` is part of the baseline and already asserts the business rule that a `5000` cent cart ships free, so that development test fails on the baseline.

Goals:

- Fix `shipping_fee_cents` so a subtotal equal to the threshold ships free.
- Only `shipping.py` may be modified; the development test already states the business rule and needs no change.

## 2. Fixed inputs

| Item | Value |
| --- | --- |
| `taskId` / `taskVersion` | `shipping-threshold` / `1.0.0` |
| Baseline commit | `c1ee7f8237998c7008d629ca991e26b7b22b71b5` |
| Grading image | `rust:1.91.1@sha256:867f1d1162913c401378a8504fb17fe2032c760dc316448766f150a130204aad` (`linux/amd64`) |
| Grading materials | `grading/`; `testsDigest` is `sha256:71885da2f83c757cd71d3a4f41ad6989b679bfcee9188339bfa0923841db8ac8` |
| Allowed paths | `shipping.py` |
| Grading timeout | `120` seconds |
| Container workspace / worktree | `/workspace` / `/workspace/repo` |

The baseline repository is rebuilt deterministically from `repo-src/` by [`scripts/build-sample-repo.ps1`](../../scripts/build-sample-repo.ps1): fixed author, timestamps and commit message produce the same commit SHA on every run. A rebuild replaces the whole history at that path, so when the target repository's HEAD differs from the recorded baseline the script requires an explicit `-Force`; records bound to a superseded baseline can no longer be regraded. `testsDigest` is computed over `grading/` files sorted by relative path as `sha256("<relpath>\0<size>\0<fileSha256>\n")` per file.

## 3. The three checks

| Check | Kind | Expectation |
| --- | --- | --- |
| `goal-5000` | `goal` | `shipping_fee_cents(5000) == 0` |
| `regression-4999` | `regression` | `shipping_fee_cents(4999) == 800` |
| `regression-5001` | `regression` | `shipping_fee_cents(5001) == 0` |

[`grading/run_checks.py`](grading/run_checks.py) runs each check in an isolated child process inside the container and writes the result file once after the last child finishes. A failing check only writes `status: fail`; the grading entrypoint still exits `0`, so the result file, not the exit status, carries the per-check verdict.

## 4. Calibration patches

| Patch | Content | Expectation |
| --- | --- | --- |
| [`patches/reference.patch`](patches/reference.patch) | Changes the boundary comparison to `>= FREE_SHIPPING_THRESHOLD_CENTS` | All three checks `pass`, `outcome: passed`, exit `0` |
| [`patches/regression-candidate.patch`](patches/regression-candidate.patch) | A wrong fix that hard-codes `>= 4999` | `goal-5000` and `regression-5001` pass, `regression-4999` fails, `outcome: failed`, exit `1` |
| [`fixtures/applicable.patch`](fixtures/applicable.patch) | Success-path fixture with the same content as the reference patch | All three checks `pass`, `outcome: passed`, exit `0` |

The reference patch only changes the fee implementation; `test_shipping.py` is part of the baseline, fails on the baseline and passes once the reference patch is applied. The remaining failure fixtures (blank, non-applicable and out-of-scope patches plus task-stage fixtures) are described in [fixtures/README.en.md](fixtures/README.en.md).

## 5. Directory contents

| Path | Description |
| --- | --- |
| `task.json` | Task record: fixed inputs, expected checks, allowed paths and timeouts. |
| `problem.md` | The problem statement. |
| `repo-src/` | Baseline repository sources; the script copies and commits them as the fixed baseline. |
| `grading/` | Grading materials and grading entrypoint. |
| `patches/` | Reference patch and the wrong candidate patch. |
| `fixtures/` | Success/failure patches and task-stage fixtures. |

## 6. Reproduction commands

Run every command from the repository root, with Docker Desktop running and the fixed image present locally.

```powershell
pwsh -File scripts/build-sample-repo.ps1
$task = "tasks/shipping-threshold/task.json"
cargo run -- task validate --task $task
cargo run -- grade --task $task --baseline
cargo run -- grade --task $task --candidate tasks/shipping-threshold/patches/reference.patch
cargo run -- grade --task $task --candidate tasks/shipping-threshold/patches/regression-candidate.patch
```

| Command | Exit code | Verdict |
| --- | --- | --- |
| `task validate` | `0` | Task is valid; baseline commit, image and materials digest match. |
| `--baseline` | `1` | `outcome: failed`; `goal-5000` fails while both regressions pass. |
| `reference.patch` | `0` | `outcome: passed`; all three checks pass. |
| `regression-candidate.patch` | `1` | `outcome: failed`; `regression-4999` fails. |

Failure fixtures:

```powershell
cargo run -- grade --task $task --candidate tasks/shipping-threshold/fixtures/blank.patch
cargo run -- grade --task $task --candidate tasks/shipping-threshold/fixtures/not-applicable.patch
cargo run -- grade --task $task --candidate tasks/shipping-threshold/fixtures/out-of-scope.patch
cargo run -- grade --task tasks/shipping-threshold/fixtures/task.bad-image.json --candidate tasks/shipping-threshold/fixtures/applicable.patch
cargo run -- grade --task tasks/shipping-threshold/fixtures/task.short-timeout.json --candidate tasks/shipping-threshold/fixtures/applicable.patch
cargo run -- grade --task tasks/shipping-threshold/fixtures/task.missing-check.json --candidate tasks/shipping-threshold/fixtures/applicable.patch
cargo run -- grade --task tasks/shipping-threshold/fixtures/task.duplicate-check.json --candidate tasks/shipping-threshold/fixtures/applicable.patch
cargo run -- grade --task tasks/shipping-threshold/fixtures/task.exit7.json --candidate tasks/shipping-threshold/fixtures/applicable.patch
cargo run -- grade --task tasks/shipping-threshold/fixtures/task.bad-platform.json --baseline
cargo run -- grade --task tasks/shipping-threshold/fixtures/task.malformed.json --baseline
```

`blank.patch` is equivalent to `--baseline` and exits `1`; `not-applicable.patch` records `patch-apply`/`patch-apply-failed` and exits `1`; `out-of-scope.patch` records `patch-scope`/`path-not-allowed` and exits `1`; the task-stage fixtures record `environment`, `grading-timeout` and `grading-incomplete` respectively and exit `2`. Preconditions and target codes for each fixture are in [fixtures/README.en.md](fixtures/README.en.md).

## 7. Related documents

- [Usage](../../docs/usage.en.md): arguments, exit codes, error codes and record fields for `run`, `grade`, `regrade` and `task validate`.
- [Failure fixtures](fixtures/README.en.md): valid preconditions, target stages and codes for every fixture.
- [Desensitized grade-record sample](../../examples/grade-record.sample.json): a passing reference-patch record.

## 8. Agent run, regrade and recovery

`run` starts a scripted (or real) model on the fixed baseline, completes read/edit/test and an explicit commit, and hands the candidate patch to the same grader. The sample configuration is [`run-config.example.json`](run-config.example.json); scripted models live in [`fixtures/agent-scripts/`](fixtures/agent-scripts/).

```powershell
cargo run -- run --task tasks/shipping-threshold/task.json `
  --config tasks/shipping-threshold/run-config.example.json `
  --model-script tasks/shipping-threshold/fixtures/agent-scripts/fix-and-commit.json --json
```

Expected exit `0`: `fix-and-commit.json` reads the failing `5000`-cent test, edits `shipping.py`, retests successfully and commits `shipping.py`; grading `goal-5000`, `regression-4999` and `regression-5001` all pass, with `grading.regradable=true`.

Failure and budget scenarios use `fixtures/run-config.budget3.json`, `fixtures/run-config.wallclock1.json`, `fixtures/run-config.missing-test-command.json`, `fixtures/run-config.thinking-enabled.json`, plus `no-commit.json`, `budget-exhausted.json` and `slow.json`. Isolation uses `fixtures/task.probe-checks.json` with `isolation-first.json`/`isolation-second.json`: the first run writes and reads back a marker, and the grading-side `PROBE` line reports no hits; the second run ends with a stable `not-found` and no candidate.

Regrade a regradable run by the exact `grading.recordId`; for a non-regradable run (including a grade lock conflict), re-grade with the run directory's `task.anchored.json` and `candidate.patch`. Before recovery, verify the `task.json` digest, the three absolute anchors and the candidate size/digest. Commands and ordering are in [usage section 10](../../docs/usage.en.md#10-rpatchtrial-run-phase-02).

