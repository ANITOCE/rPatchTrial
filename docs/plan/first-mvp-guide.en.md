# rPatchTrial First MVP Development Guide

[中文](first-mvp-guide.md)

> **Sealed (2026-11-30)** — Both phases of the first MVP are complete and passed the project-level acceptance, so this guide is sealed. Later iterations use a new guide and state how they revise or replace this one.

## Document Information

- Project and scenario — `rPatchTrial`, first MVP of a new project
- Guide and version — `first-mvp`, `0.3.0`
- Status — `done`; the requester confirmed the project-level acceptance and the seal on 2026-11-30
- Owner, creation date, and last updated date — rPatchTrial requester, 2026-11-24, 2026-11-30
- Workflow tools — shared workflow manual 4.1, Spec Kit 1.2.5, Superpowers 7.0.1, GitHub Copilot CLI 1.0.111 in skills mode

## 1. Overview

### 1.1 Background and Motivation

rPatchTrial measures code-agent repairs against fixed defect tasks in an independent grading environment. Developers can inspect diffs, tool feedback, scores, and the stage at which a run stopped. They can then compare outcomes, elapsed time, and model calls across agent strategies using the same task inputs. Model output may vary between runs. Reproducibility means being able to verify the task inputs and grading rules.

### 1.2 Verifiable Goals

- `G1` Fixed task — Run one purpose-built task from a known repository commit, Linux image, issue description, test definitions, and budget. Run artifacts identify the inputs actually used.
- `G2` Agent loop — A single real model reads and edits code through tools, runs development tests, and receives test results in a later model request. The run ends within budget, submitting a patch or recording why it ended without a submission.
- `G3` Workspace isolation — Each execution and each grading attempt creates its own in-container workspace from the fixed commit. Temporary changes from a prior run or the execution workspace cannot write into the grading workspace.
- `G4` Independent grading — Run the grader directly from the Windows CLI. The baseline fails the target assertion and passes regression tests. The known-good patch passes both test groups and yields the same verdict when regraded.
- `G5` Inspectable evidence — The run directory contains the configuration, patch or no-submission marker, tool actions and results, elapsed time, model request count, and grading evidence. Reports distinguish candidate rejection, budget exhaustion, and environment or platform failure.

### 1.3 Non-Goals

Official SWE-bench grading is a confirmed target for a future iteration. Batch orchestration, automated multi-agent comparisons, and distributed execution are also outside the first release.

### 1.4 Scope

The first release covers a native Rust CLI on one Windows host, serial execution, one agent, one model API with tool calling, and one purpose-built task that takes a local Git repository and full commit SHA as input. Two CLI entry points run tasks and grade independently, including baseline calibration and patch regrading. Users inspect experiment artifacts directly in local run directories.

### 1.5 Terms and Prior Guide

- A **task** binds the issue description, fixed Git baseline, runtime, development tests, controlled acceptance rules, and default budget. A **run** is one execution attempt with its own identifier and artifact directory.
- A **candidate patch** is the Git diff against the baseline at agent submission. A **reference patch** is used to calibrate the task. **Grading** starts from the baseline and uses grader-controlled target and regression tests to determine the candidate verdict.
- This is the first development guide for rPatchTrial.

### 1.6 Alternatives, Tradeoffs, and Assumptions

- **In-container workspaces (selected by the requester).** Each container holds its own working tree. Windows stores the patch and evidence. Linux governs checkout paths, line endings, and file behavior. Tool records, exported artifacts, and container logs support investigation of intermediate states.
- **Separate Windows directories mounted into containers (considered).** The working files are directly inspectable in Windows. Host-to-container path, line-ending, and permission behavior requires additional verification.
- **First task selection.** Use a small, purpose-built defect based on a realistic business rule. A real GitHub issue is useful for measuring repair in an external repository and introduces variables such as repository history, dependencies, and the build environment. A purpose-built scenario with multiple business rules increases both difficulty and calibration effort. One shipping threshold lets three adjacent inputs reveal the original defect, a correct repair, and a repair that introduces a regression. That is sufficient to validate the first release of the test bench.
- **Environment verification.** Phase 01 verifies the task and controls in Section 3.1 on the Docker Linux engine. Phase 02 uses one service for which credentials are available and records the actual service and model identifiers in acceptance evidence.

## 2. Constitution (Project Governance)

- **Traceable inputs.** Resolve and record the full Git commit, actual image identifier, and acceptance-test version or digest. Commit `Cargo.lock` and pin the fixture toolchain and dependencies. Run controls under the same input conditions as candidates.
- **Independent grading.** The first release evaluates ordinary code repairs against trusted tasks and images. The grader controls the fixed tests and entry point, protects read-only acceptance materials, and enforces the repository paths the task permits a candidate to modify. The reference patch and grading tests are confined to the grading side. A submitted Git diff carries the candidate to a grading workspace recreated from the baseline.
- **Controlled execution.** The agent accesses its workspace and configured development tests through controlled tools. The host holds model API credentials and sends model requests. Run tasks as a non-root user in unprivileged containers with networking disabled. Keep each workspace inside its container.
- **Evidence-backed outcomes.** Grade from observed patch application and test results. Retain the failed stage and raw evidence. Bound the agent, model requests, tools, and grading, and handle timeouts, process termination, and container cleanup. Exclude credentials and authorization headers from records.
- **Quality and change control.** Rust formatting, static checks, and automated tests pass. Follow the [shared workflow manual](../templates/spec-code.en.md) for TDD, one checkout, one feature branch per Phase, and one writer. P7 approval covers routine tests in the approved scope. Keep evidence per task at P9. Obtain human approval for Constitution changes and synchronize the working artifacts.

## 3. Global Technical Constraints

- **Host and runtime.** The native Windows Rust CLI uses `clap`, `serde`, and `serde_json`. `reqwest` and Tokio handle the model API and bounded asynchronous I/O. Git CLI identifies versions and produces patches. Docker runs Linux containers. The first model integration uses one HTTP protocol and service with structured tool calling.
- **Workspaces and operations.** The execution container retains its workspace throughout a run and offers tools to read, edit, run configured tests, and explicitly submit. Submission freezes the nonempty Git diff from the baseline for paths selected by the agent, including additions, modifications, and deletions. Return ordinary tool failures to the agent as feedback. The independent grading container receives the baseline, fixed acceptance materials, and patch. Acceptance materials live outside the candidate tree. Supply task materials and the baseline copy through a controlled transfer. Both workspaces are writable in their respective containers.
- **Budgets.** The wall-clock deadline bounds the entire agent stage. Count actual model request attempts toward the request limit. The last response can be processed within the deadline. When another request is needed and the limit has been reached, stop and record budget exhaustion. Grading uses a separate deadline.
- **Outcomes.** Once the task inputs have been verified, reject a candidate if its patch cannot be applied or there is explicit evidence of a candidate compilation or test failure. Record a stage error and leave the grade empty when Docker, image, or dependency setup fails, or when a grading timeout prevents a reliable verdict. Retain the agent stop reason, grade verdict, and stage errors so a post-submission grader failure remains traceable to the original patch.
- **Artifacts and regrading.** A local Windows directory stores the resolved task and run configuration, submitted patch when present, tool actions and results, timings, request count, grading report, and error stage. Regrading uses the saved candidate and task configuration to verify the original commit, image, and acceptance materials supplied by the operator. Missing or mismatched inputs produce an error that names the stage. Each grading attempt writes a new record and preserves prior records.
- **Verification.** Use native Rust tests for data, budgets, and error handling, and a controlled model double for repeatable multi-turn feedback and error tests. Verify real Linux containers with the fixture and perform end-to-end acceptance with the configured real model.

### 3.1 First Task · Free Shipping at the Threshold

The task ID is `shipping-threshold`. It uses a Python shipping fee function, `shipping_fee_cents(subtotal_cents)`, with standard library dependencies only. The input is a positive integer subtotal in cents. Orders at or above `5000` cents ship free. Orders below `5000` cents cost `800` cents to ship. The baseline waives the fee only above `5000` cents, so an order of exactly `5000` cents still costs `800` cents to ship.

The agent receives the issue description, fixed baseline code, and a development test that reproduces the failure at `5000` cents. The shipping implementation is the permitted scope of the patch. The grader runs its own target and regression assertions in a clean workspace.

- **Target assertion.** The fee for an order of `5000` cents is `0` cents.
- **Regression assertions.** The fee for an order of `4999` cents is `800` cents, and the fee for an order of `5001` cents is `0` cents.
- **Calibration controls.** The unpatched baseline fails only the target assertion. The reference patch passes all three assertions. A bad candidate that waives the fee for orders of `4999` cents or more passes the target assertion and the regression assertion at `5001` cents. It fails the regression assertion at `4999` cents. The grader must reject that candidate.

The task runs offline. Phase 01 builds and calibrates the fixture repository, reference patch, and acceptance tests. Verify that grading runs all three specified checks and preserves individual results. If the grader skips an expected check, record a grading-stage error and leave the grade empty. Phase 02 reuses the same task and grading inputs. A controlled model double verifies actual development test failure feedback, repair, a passing rerun, submission, and independent grading. A live model run verifies the path from the actual API to the grader.

## 4. Development Roadmap

### 4.1 Roadmap Overview

| Phase | Name | Goals | Dependencies | Public deliverable summary | Status |
|---|---|---|---|---|---|
| Phase 01 | Fixed Task and Independent Grading | G1, G3, G4, G5 | None | Task definition, purpose-built fixture, grading and regrading entry point | `done` |
| Phase 02 | Real Agent Loop and Run Evidence | G1–G5 | Phase 01 | In-container agent tool loop, patch handoff, complete run records | `done` |

### 4.2 Phase Entries

#### Phase 01 · Fixed Task and Independent Grading

- Goal and associated G IDs — Calibrate one fixed task on Windows and deliver standalone grading and grading evidence (G1, G3, G4, G5).
- In scope — Task input parsing and validation, the `shipping-threshold` fixture and reference patch (see Section 3.1 of this guide), Linux grading container, independent grading and regrading CLI, and local grading evidence.
- Out of scope — Phase 02 delivers real model calls and the agent execution container.
- Dependencies — No earlier Phase. The verification environment has Windows Rust, Git, and a working Docker Linux engine.
- Public deliverable summary — Fixture, Windows grading CLI, example grading results, and reproduction instructions.
- Testable acceptance criteria and associated G IDs

  - `P01-A1` The same task records the same baseline SHA, image, and grading test identifiers. An unresolved fixed input yields an error that names the stage (G1, G5).
  - `P01-A2` For `shipping-threshold`, the unpatched baseline fails the target assertion at `5000` cents and passes both regression assertions. The reference patch passes all assertions. Two independent regrades agree. Each control run and regrade retains individual results for all three expected checks (G3, G4, G5).
  - `P01-A3` Reject the bad `shipping-threshold` candidate for its regression at `4999` cents even though it passes the target assertion. Reject a patch that cannot apply to the verified baseline. Simulate an environment setup failure, a grading timeout, and a grader that skips an expected check. Each records an error stage and leaves the grade empty (G4, G5).

- Status and public commit or PR references — `done`. P0–P13 completed and passed independent review: the fixed task, the `shipping-threshold` fixture, the Windows grading/regrading CLI, the failure-fixture matrix and a desensitized sample record are delivered, and candidate `2955e5a` passed the full gates and the real-container calibration. `feat/first-mvp-phase1` has been merged into `feat/first-mvp`; after the project-level acceptance passed and the requester confirmed it on 2026-11-30, the phase is marked `done`, and the public delivery completes when the overall PR [#2](https://github.com/ANITOCE/rPatchTrial/pull/2) merges into `main`.

#### Phase 02 · Real Agent Loop and Run Evidence

- Goal and associated G IDs — Connect a real model, an independent execution container, a candidate patch, and the grader in a single run against the calibrated task (G1–G5).
- In scope — One tool-calling model API, read/edit/test and explicit submission, call and time budgets, execution container lifecycle, patch handoff to the Phase 01 grader, and complete run artifacts and error evidence.
- Out of scope — Additional model providers and official SWE-bench integration belong to future iterations.
- Dependencies — Phase 01 has merged and passed post-merge verification. A real model service is configured for tool calling.
- Public deliverable summary — Windows `run` instructions, independent regrading instructions, and sanitized sample results.
- Testable acceptance criteria and associated G IDs

  - `P02-A1` In at least one live run, the model reads, edits, and tests code, receives test results in a later request, explicitly submits a nonempty patch, and gets an independent grade (G1, G2, G4, G5).
  - `P02-A2` After the execution container writes a temporary marker, the grader and the next run start without it. The baseline can be verified in all three workspaces (G3).
  - `P02-A3` A controlled model triggers natural termination without submission, budget exhaustion, and tool environment failure. Verify each record, actual request counts, and applicable container cleanup evidence. Independently regrading a saved task and candidate produces a new record traceable to the original grade (G2, G4, G5).
  - `P02-A4` Use a controlled model to run the actual `shipping-threshold` development test, read its failure, edit the shipping implementation, rerun the test successfully, and submit. The run record links the failure result, later model request, edit, rerun, and submission. All three independent grading checks pass (G2, G4, G5).

- Status and public commit or PR references — `done`. P0–P13 completed and passed independent review: the `run` entry point, the execution container and tool loop, complete run records and their invariants, execution/grading workspace isolation, budget and abnormal-termination classification, regrading and recovery, and the bilingual usage instructions with a desensitized run-record sample are delivered. Candidate `6c74c13` passed the full gates, the real-container acceptance and the live-model loop, and the merge commit `8c61a08` passed the full gates again. `feat/first-mvp-phase2` has been merged into `feat/first-mvp`; after the project-level acceptance passed and the requester confirmed it on 2026-11-30, the phase is marked `done`, and the public delivery completes when the overall PR [#2](https://github.com/ANITOCE/rPatchTrial/pull/2) merges into `main`.

### 4.3 Sequencing and Independent Work

Establish the reliability of the task and grader first. Phase 01 controls and regrading run independently from the CLI. Phase 02 reuses the verified grading entry point and carries the same task inputs through both sides. Each Phase spans P0–P13. Start a dependent Phase after its prerequisite merges and passes verification.

## 5. Shared Phase Rules

Record execution in one language using the [Phase template](../templates/phase-template.en.md) and copy the corresponding Section 4.2 entry verbatim in that language. `copilot-lead` coordinates dependencies, status, and handoffs. `copilot-exec` runs each Phase in a new session. Obtain requester approval for bilingual revisions that materially change goals, boundaries, dependencies, or acceptance criteria. Synchronize affected Phase and review artifacts. P13 synchronizes public statuses and references in both guides.

## 6. Review and Acceptance

### 6.1 Review Gates

- Enter P0 after the requester approves the specific bilingual guide revision. The first Phase establishes the project Constitution from that guide.
- P7 and P11 use fresh, independent `codex-review` sessions and require requester approval of the relevant artifacts or candidate revision. At P12 the requester chooses the integration method. Verify the integrated commit after merge, then record the result at P13.

### 6.2 Project Acceptance (Before Sealing)

- [x] Both Phases are `done` and evidence maps every Phase acceptance criterion to `G1`–`G5`.
- [x] On Windows, a real agent completes a run against the calibrated fixture and receives an independent grade in a Linux container. Independently regrading its patch produces the same verdict and retains a separate record.
- [x] Evidence is available for the baseline, reference patch, bad candidate, no submission, budget exhaustion, and platform failure. The controls and candidate use the same fixed grading inputs.
- [x] Governance and quality checks pass. Open issues are closed or carried forward with requester approval. Branch disposition is recorded.
- [x] Both guides agree on content, status, and public references. Proposed changes pass publication boundary checks.
- Acceptance conclusion (2026-11-30) — The requester confirmed that the project-level acceptance is complete, with a `fully passed` review conclusion. Both phases are marked `done`, and this guide is sealed per [Section 9](#9-seal-both-guide-versions). Evidence includes the independent P7 and P11 reviews of both phases, the live-model run and independent grade, the calibration controls and failure fixtures, the post-merge full gates, and the bilingual and publication-boundary checks.

### 6.3 Regression Strategy

This is the first MVP. Phase 02 preserves the Phase 01 CLI, calibration controls, and regrading behavior. After merge, rerun the established grading checks and new agent paths on Windows.

## 7. Risks and Open Issues

- `R1` Docker Linux engine availability requires verification. In Phase 01, check engine connectivity and execution of the fixed image on Windows before container-dependent acceptance.
- `R2` Live model use depends on working tool-calling configuration and credentials. Confirm one service and model before Phase 02. The operator supplies credentials locally at runtime.
- `R3` Changes to the image or test materials can invalidate calibration. Record and pin the actual inputs and repeat controls in independent workspaces.

## 8. Change History

- `0.1.0` (2026-11-24) — `codex-brainstorm` drafted the bilingual first MVP design. The requester selected in-container workspaces. The bilingual revision awaits requester review and approval.
- `0.2.0` (2026-11-24) — `codex-brainstorm` defined the `shipping-threshold` issue, development test, and grading controls. Phase 01 acceptance now includes a candidate that passes the target assertion and introduces a regression. The bilingual revision awaits requester review and approval.
- `0.3.0` (2026-11-24) — `codex-brainstorm` documented the task choice, individual check evidence and handling of missing checks, and the controlled Phase 02 test feedback loop. The bilingual revision awaits requester review and approval.
- `0.3.0` (2026-11-25) — The requester instructed the start of Phase 01 P0. The current bilingual revision is recorded as `accepted`.
- `0.3.0` (2026-11-30) — After both phases were integrated locally and passed post-merge verification, the roadmap status moved to `pr-pending` and the overall PR reference and the current project-acceptance progress were recorded.
- `0.3.0` (2026-11-30) — The project-level acceptance passed with a `fully passed` review; both phases are `done` and the bilingual guides are sealed.

## 9. Seal Both Guide Versions

After Section 6.2 passes, obtain requester approval to seal both guides. Set both versions to `done`, record the sealing date, add a read-only banner, set local read-only attributes, and commit `docs: seal development guide first-mvp`. Verify both attributes, the sealing commit, and the date. Record how any later iteration relates to this guide in a new guide.

Sealing record — 2026-11-30: after the project-level acceptance passed, the requester confirmed the seal. Both guides are `done`, carry the seal banner and date, and have local read-only attributes set. The sealing commit is `docs: seal development guide first-mvp`.
