# shipping-threshold failure fixtures

[中文](README.md)

These fixtures verify the stage classification and empty-grading rules of US1. Run every command from the repository root and assume the sample repository has been built as described in T021 (`pwsh -File scripts/build-sample-repo.ps1`), so every fixture keeps a valid precondition: the task file parses, the baseline commit and the grading-materials digest match, and only the target field or target stage is deliberately broken.

The `task validate` column records the expected exit code of `cargo run -- task validate --task <fixture>`; the `grade` column records the expected verdict of `cargo run -- grade --task <fixture> ...`.

## Patch fixtures

| Fixture | Valid preconditions | Target stage / code | `grade` exit code |
| --- | --- | --- | --- |
| `applicable.patch` | Changes only the threshold comparison in `shipping.py` to `>=`, and `git apply --check` passes on the fixed baseline | None (all three checks `pass`) | `0` |
| `blank.patch` | 0-byte file, equivalent to `--baseline` | None (`goal-5000` fails) | `1` |
| `not-applicable.patch` | Path `shipping.py` is inside `allowedPaths`, but the context does not match the fixed baseline, so `git apply` fails | `patch-apply` / `patch-apply-failed` | `1` |
| `out-of-scope.patch` | Valid patch format that adds `README.md` | `patch-scope` / `path-not-allowed` | `1` |

Use the patch fixtures together with the main `task.json`; in the records of `not-applicable` and `out-of-scope` all three checks are not executed (`executed=false`) and `outcome` is `failed`.

## Task-stage fixtures

All task fixtures are used together with `fixtures/applicable.patch` (`task.bad-platform.json` and `task.malformed.json` also work with `--baseline`); apart from the target field, the remaining inputs match the main task.

| Fixture | Valid preconditions and deliberate defect | Target stage / code | `grade` exit code | `task validate` exit code |
| --- | --- | --- | --- | --- |
| `task.bad-image.json` | Structure and materials are valid; `image.digest` is changed to a digest that does not exist locally | `environment` / `image-unavailable` | `2` | `2` |
| `task.bad-platform.json` | The remaining fields are valid; `image.platform` is changed to `linux/arm64` | `task-input` / `task-schema` | `2` | `2` |
| `task.malformed.json` | The file exists but the JSON is truncated | `task-input` / `task-parse` | `2` | `2` |
| `task.short-timeout.json` | The materials digest matches `slow-grading`; `timeouts.gradingSeconds` is `1` while the grading script waits 30 seconds first | `grading-timeout` / `timeout` | `2` | `0` |
| `task.missing-check.json` | `expectedChecks` keeps the three checks while `missing-grading` emits only `goal-5000` and `regression-4999` | `grading-incomplete` / `missing-check` | `2` | `0` |
| `task.duplicate-check.json` | All three checks execute while `duplicate-grading` emits `goal-5000` twice | `grading-incomplete` / `duplicate-check` | `2` | `0` |
| `task.exit7.json` | `exit7-grading` writes the complete three results and then exits `7` | `grading-incomplete` / `entrypoint-nonzero` | `2` | `0` |

Notes:

- `task validate` on `task.bad-image.json` reports `task-input` / `image-missing` through the CLI input validation (exit `2`); `grade` reports `environment` / `image-unavailable` during the image precheck.
- In the record of `task.missing-check.json`, `regression-5001` is `executed=false`; the records of `task.duplicate-check.json` and `task.exit7.json` keep the complete three executed results, but none of them yields a candidate verdict.
- In the record of `task.malformed.json`, `task` is `null` and `checks` is an empty array, while `taskSource` and `timing` are still present.

## Grading script directories

| Directory | Behavior |
| --- | --- |
| `../grading/` | Main grading script: runs the three checks in subprocesses, writes the result file once after all of them finish and exits `0`. |
| `slow-grading/` | Same as the main script but waits 30 seconds before writing the result, used to trigger the grading time limit. |
| `missing-grading/` | Emits only `goal-5000` and `regression-4999`, used to trigger the missing-check rule. |
| `duplicate-grading/` | Emits `goal-5000` twice plus the other two checks, used to trigger the duplicate check. |
| `exit7-grading/` | Writes the complete three results and then exits with `7`, used to trigger `entrypoint-nonzero`. |

Every directory's `testsDigest` is computed with the formula `sha256("<relpath>\0<size>\0<fileSha256>\n")` and written into the corresponding `task.*.json`.

## Reproduction commands

```powershell
cargo run -- grade --task tasks/shipping-threshold/task.json --baseline
cargo run -- grade --task tasks/shipping-threshold/task.json --candidate tasks/shipping-threshold/fixtures/applicable.patch
cargo run -- grade --task tasks/shipping-threshold/task.json --candidate tasks/shipping-threshold/fixtures/blank.patch
cargo run -- grade --task tasks/shipping-threshold/task.json --candidate tasks/shipping-threshold/fixtures/not-applicable.patch
cargo run -- grade --task tasks/shipping-threshold/task.json --candidate tasks/shipping-threshold/fixtures/out-of-scope.patch
cargo run -- grade --task tasks/shipping-threshold/fixtures/task.bad-image.json --candidate tasks/shipping-threshold/fixtures/applicable.patch
cargo run -- grade --task tasks/shipping-threshold/fixtures/task.bad-platform.json --baseline
cargo run -- grade --task tasks/shipping-threshold/fixtures/task.malformed.json --baseline
cargo run -- grade --task tasks/shipping-threshold/fixtures/task.short-timeout.json --candidate tasks/shipping-threshold/fixtures/applicable.patch
cargo run -- grade --task tasks/shipping-threshold/fixtures/task.missing-check.json --candidate tasks/shipping-threshold/fixtures/applicable.patch
cargo run -- grade --task tasks/shipping-threshold/fixtures/task.duplicate-check.json --candidate tasks/shipping-threshold/fixtures/applicable.patch
cargo run -- grade --task tasks/shipping-threshold/fixtures/task.exit7.json --candidate tasks/shipping-threshold/fixtures/applicable.patch
```
