# rPatchTrial

[中文](README.md)

rPatchTrial measures how well code agents fix bugs by using fixed defect tasks and an independent acceptance environment. Developers can review the changes, tool feedback and grading, see exactly which step failed, and compare agent strategies on identical task inputs. The native Windows Rust CLI delivers two layers: candidates enter only as Git patches, grading restarts from the fixed commit in a clean Docker Linux container and writes a reviewable per-check record; `run` drives a real model inside an isolated execution container to read, edit and test code and to commit explicitly, recording every model request, tool result, budget and end reason.

## Current scope

- Complete (Phase 01): the fixed `shipping-threshold` task, the `grade`/`regrade`/`task validate` CLI entries, reference and wrong-candidate calibration, failure fixtures, grade records and regrade.
- Complete (Phase 02): the `run` entry point driving a real model through the execution container and tool loop, complete run records and their invariants, execution/grading workspace isolation, budget and abnormal-termination classification, regrading and anchored recovery. Both phases are `done` and passed the project-level acceptance; the overall PR [#2](https://github.com/ANITOCE/rPatchTrial/pull/2) delivers them to `main`.
- The development guide (`first-mvp` `0.3.0`) is sealed; later iterations use a new guide that states how it supersedes this one.
- Later iterations: official SWE-bench integration, additional model providers and batch orchestration.

## Prerequisites

- Windows 10/11, Rust `1.96.0` (see `rust-toolchain.toml`), Git `2.42` or newer.
- Docker Desktop is running, `docker context show` returns `desktop-linux`, and the grading image `rust:1.91.1@sha256:867f1d1162913c401378a8504fb17fe2032c760dc316448766f150a130204aad` exists locally. Grading uses `--pull=never` and never pulls silently.

## Quick start

```powershell
cargo build
pwsh -File scripts/build-sample-repo.ps1
$task = "tasks/shipping-threshold/task.json"
cargo run -- task validate --task $task
cargo run -- grade --task $task --baseline
cargo run -- grade --task $task --candidate tasks/shipping-threshold/patches/reference.patch
```

The unmodified baseline exits `1`; the reference patch exits `0`. Each run writes a grade record under `runs/<recordId>`.

## Documentation

- [Development guide (sealed)](docs/plan/first-mvp-guide.en.md): roadmap, phase status, acceptance criteria and the sealing record ([中文](docs/plan/first-mvp-guide.md)).
- [Usage](docs/usage.en.md): arguments, exit codes, error codes and record fields for `run`, `grade`, `regrade` and `task validate` ([中文](docs/usage.md)).
- [Task description](tasks/shipping-threshold/README.en.md): problem, fixed inputs, the three checks, reference/wrong patches and reproduction commands ([中文](tasks/shipping-threshold/README.md)).
- [Problem statement](tasks/shipping-threshold/problem.md).
- [Failure fixtures](tasks/shipping-threshold/fixtures/README.en.md): target stages, error codes and valid preconditions.
- [Desensitized grade-record sample](examples/grade-record.sample.json).
- [Desensitized run-record sample](examples/run-record.sample.json): a complete record produced by `run`, with the model-visible JSON tool bodies and five host paths desensitized.

## Repository layout

| Path | Description |
| --- | --- |
| `Cargo.toml`, `rust-toolchain.toml` | Rust workspace and pinned toolchain. |
| `src/` | CLI, task validation, grading orchestration, Docker and Git calls, record model. |
| `tests/` | Unit, integration and `#[ignore]` real-container tests. |
| `tasks/shipping-threshold/` | Fixed task, grading materials, patches and fixtures. |
| `scripts/build-sample-repo.ps1` | Deterministically rebuilds the sample baseline repository. |
| `docs/usage.md` | Usage guide. |
| `examples/grade-record.sample.json`, `examples/run-record.sample.json` | Desensitized grade-record and run-record samples. |
| `runs/` | Local grade records, not committed. |

## Quality checks

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Real-container tests that need Docker and the fixed image:

```powershell
cargo test -- --ignored --nocapture
```

## Notes

- `taskSource`, the task snapshot, per-check results and logs in a grade record make fixed inputs and failure stages reviewable.
- Credentials and authorization headers are never written to stdout, stderr or records. Grading reads no model-service credentials; `run` reads the model key only from the environment variable named in the run config and never persists it.
- `runs/` is a local records directory and is listed in `.gitignore`.

## License

MIT, see [LICENSE](LICENSE).
