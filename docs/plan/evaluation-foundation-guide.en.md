# rPatchTrial · Evaluation Foundation Development Guide

[简体中文](evaluation-foundation-guide.md)

> **Sealed (2026-12-09)** — Phase 01 of the evaluation foundation is complete and passed project-level acceptance, so this guide is sealed. Later iterations create a new guide and note the relationship to this sealed version.

## Document Information

- Project and scenario — rPatchTrial, an iteration after the first MVP.
- Guide identifier and version — `evaluation-foundation`, `0.1.0`.
- Status — `done`, sealed by the project owner on 2026-12-09 after confirming project-level acceptance.
- Owner, created, and last updated — rPatchTrial project owner, 2026-12-07, 2026-12-09.
- Public repository — [ANITOCE/rPatchTrial](https://github.com/ANITOCE/rPatchTrial).
- Verification tools — SWE-bench `5.0.2`, Docker Desktop Linux amd64, Git, and external CLI candidate Pi `1.8.0`.

## 1. Overview

### 1.1 Background and Motivation

The first MVP runs an agent on a fixed task, freezes its candidate, and grades the patch independently. The subsequent goal is a single rPatchTrial entry point that produces an independent report for one selected workflow, agent CLI, model, and SWE-bench task set per run. The current DeepSeek service is the default. Users can configure other providers, and the selected agent uses the evaluation's effective model configuration. The report should identify the configuration actually used, the patches submitted, and the instances covered by official grading.

### 1.2 Verifiable Goals

- `G1` — Define the minimum contracts for evaluation intake, workflow execution, agent CLI, candidate freezing, official scoring, and reporting. Assign ownership of inputs, outputs, budgets, and terminal states at each boundary and check them against boundary scenarios.
- `G2` — Use the official scorer in the target environment to run the gold patch and an applicable negative control for one fixed instance. Obtain separate resolved and unresolved per-instance results with traceable baselines, patches, run identifiers, and scoring evidence.
- `G3` — Verify that one open-source agent CLI can run non-interactively in the target environment, use the specified model configuration against the live DeepSeek service, provide verifiable model and termination evidence, and complete controlled read-only planning and writable repair controls. Evaluate Pi first and select the CLI on actual results.

### 1.3 Non-Goals

The integrated evaluation entry point and the two product workflows belong to a later iteration, including adapting the built-in agent CLI, integrating the external CLI, running a task batch, and generating the product report. Users will be able to compare any two reports themselves. An automated comparator, comprehensive provider support, and benchmark rankings are outside this phase.

### 1.4 Scope

- In scope — Minimum interface contracts, official positive and negative scoring controls for one SWE-bench instance, and an external CLI probe with a verification summary.
- Out of scope — Full implementation of direct repair and plan-then-repair, end-to-end integration of both the default and external CLIs, and evaluation of a fixed small task batch. YAML fields, selection arguments, plan handoff format, context compaction, host proxy transport, and process isolation implementation are deferred to development design.

### 1.5 Terms and Prior Guide

- A **workflow** is defined in its own YAML and describes stage order and handoffs. An **evaluation configuration** selects the workflow, agent CLI, model, and fixed task set for one run.
- A **confirmed candidate** is a commit verified and recorded by the host. Freezing exports its non-empty Git diff against the fixed baseline and binds it to the candidate commit, patch digest, and byte count.
- This guide carries forward fixed inputs, independent grading, and evidence traceability from the [first MVP development guide](first-mvp-guide.en.md). The first MVP supplies the regression baseline for the existing CLI and grading capabilities.

### 1.6 Alternatives, Tradeoffs, and Assumptions

- **Host-proxied model calls.** The host holds service credentials, enforces request budgets, and records model request and response information. The built-in and external agents share the stage CLI boundary. This approach requires a controlled connection between the agent and the host.
- **Direct model calls from each agent CLI.** Individual adapters require less wiring. Budget enforcement and model evidence depend on each CLI. This approach would require revising the existing credential ownership rule.
- The project owner selected the host proxy. Planning and repair share the agent budget for one instance, and scoring has its own budget. The controlled connection and task-container isolation must be verified in the selected runtime.
- The single-instance official scoring controls and local Pi loopback probes provide preliminary evidence. Final CLI selection depends on the live service and target runtime results.

## 2. Constitution (Project Governance)

- This design carries forward Constitution `1.0.0`. The host holds real service credentials and makes model requests. Agents use the controlled model interface. Records exclude credentials and authorization headers.
- The agent workspace is isolated from independent scoring. Task containers run without elevated privileges, as non-root users, and with runtime networking disabled. The scoring side controls official tests and reference patches and applies the candidate from the fixed baseline. Original grading evidence and environment errors remain traceable.
- Applicable Rust formatting, static checks, and tests must pass. Implementation, fixes, and refactoring follow TDD. Use one integration branch, one development branch per Phase, and one writer. The project owner authorizes integration, the final PR, branch deletion, and sealing.
- Pin the target instance, dependency versions, and image. Preserve lockfiles, actual image identifiers, and reproducible evidence. A replay or regrade produces a separate record.

## 3. Global Technical Constraints

Keep the Windows host, Rust CLI, Git, and Docker Linux engine. The existing `run`, `grade`, and `regrade` commands serve as regression entry points. Probes use isolated fixtures and controlled configuration. Scoring uses a pinned release of the official SWE-bench harness and its original tests and scoring logic. [Official SWE-bench evaluation guide](https://www.swebench.com/SWE-bench/guides/evaluation/)

### 3.1 Minimum Interface Contracts

1. **Evaluation intake** resolves the selected combination, defaults, and limits for one evaluation, pins the workflow version and instance list, and produces a recordable effective configuration. The host resolves credentials. The executor receives run and instance identifiers, configuration, and effective budgets.
2. **Workflow executor** schedules stages in order, checks prior artifacts and effective workspace permissions, and enforces the instance-wide agent execution deadline and any applicable stage deadlines. The host enforces read-only task workspace access during planning and saves the plan outside that workspace. Repair receives the plan reference and a writable task workspace at the same baseline. Direct repair starts at the baseline.
3. **Agent CLI and host proxy** carry out one stage call. The agent returns process status, terminal events, outputs, and workspace effects. The host enforces model request limits and timeouts, counting retries against the request budget. Model evidence distinguishes the configured identifier, observed request identifier, and live service-reported identifier. Missing observations remain unknown. The executor uses terminal events and stage outputs to decide the outcome and preserves causes including budget exhaustion, model errors, and environment errors.
4. **Candidate freezing** checks the fixed baseline and confirmed commit, persists the patch, digest, and byte count, then passes the instance and frozen artifact to the scorer. When repair runs out of budget, use the previously confirmed valid commit and preserve the stage's budget-exhausted state. Record the reason when no valid candidate exists.
5. **Official scorer** receives the instance identifier, candidate label, and frozen patch. It applies the patch and runs official tests in an independent environment, returning per-instance evidence under a separate scoring budget. A confirmed candidate may begin scoring under that budget after the agent execution budget is exhausted. Give different candidates for the same instance distinct scoring `run_id` values.
6. **Reporting** links the effective configuration, stage outcome, patch identity, scoring inputs, and original results. The per-instance report distinguishes not run, missing candidate, patch application failure, scoring error, and valid resolved or unresolved verdicts. Summaries give the planned, submitted, validly scored, and resolved counts and their denominators. The scoring result is recorded independently of the stage's stop reason.

Check public content and links in both guides before publication. Use the project's Rust checks and existing regression tests for affected entry points, and verify the probe evidence against its own acceptance criteria.

## 4. Development Roadmap

### 4.1 Roadmap Overview

| Phase | Name | Goals | Dependencies | Public Deliverable Summary | Status |
|---|---|---|---|---|---|
| Phase 01 | Evaluation contracts and feasibility | G1, G2, G3 | First MVP delivered | Minimum contracts and findings from both probes | `done` |

### 4.2 Phase Entries

#### Phase 01 · Evaluation Contracts and Feasibility

- Goals — Define end-to-end handoffs for G1, pass official scoring controls for G2, and qualify one open-source CLI for G3.
- In scope — Section 3.1 contracts, a single-instance scoring check, and verification of the open-source CLI against a live service and stage permissions.
- Out of scope — Implementing and integrating the evaluation pipeline, running the fixed small task batch, and producing the product report.
- Dependencies — Existing entry points and independent grading from the first MVP.
- Public deliverable summary — Minimum interface contracts, verification conclusions, and limits on what the results cover. Detailed evidence follows the project's disclosure boundary.
- `AC-01` (G1) — Check the responsibilities and handoffs for all six steps. Cover normal read-only planning and writable repair, budget exhaustion with or without a confirmed candidate, process exit code zero with a recorded model error, and scoring infrastructure failure for a valid candidate. Define the expected stage state, candidate, and scoring coverage in each case.
- `AC-02` (G2) — Under the same instance, baseline, scorer, and image conditions, both non-empty patches apply successfully. The official gold patch passes target and regression checks and is resolved. The negative control runs the expected checks and is unresolved. Link each per-instance test result to the frozen patch, unique scoring identifier, and runtime.
- `AC-03` (G3) — One open-source CLI calls live DeepSeek non-interactively through a throwaway host proxy probe and exercises stage permissions within the same selected evaluation runtime and isolation boundary. Check the configured and actually requested model, along with the live service-reported model identifier or equivalent verifiable service evidence. Verify normal and error termination, readable and write-protected task workspace access during planning, a usable plan handoff, and the expected effect in the writable repair control. Any task containers used must follow Section 2. Check Pi first. If it falls short of the required evidence, record the gap and assess other candidates under the same conditions.
- Status — `done`.

### 4.3 Sequencing and Independent Work

Confirm the interfaces from evaluation intake to reporting in order. Set budget and terminal-state ownership first, then verify handoff artifacts and acceptance mappings. Scorer and external CLI validation are independent and can run in distinct isolated fixtures. Reuse evidence when its conditions and results satisfy the corresponding acceptance criteria.

## 5. Shared Phase Rules

Quote the relevant roadmap entry verbatim in the Phase record and record execution and evidence in one working language. The coordinator manages dependencies, status, and handoffs. Planning and execution start from their respective approved artifacts. Obtain owner approval for changes to goals, scope, acceptance, or dependencies, synchronize both guides, then update affected execution artifacts. Synchronize the Phase statuses in both public roadmaps at final delivery.

## 6. Review and Acceptance

### 6.1 Review Gates

- The project owner approves the guide design.
- P7 and P11 use independent reviews, and the owner explicitly approves the relevant revision or candidate. Required evidence and closed blockers gate progression.
- P12 integrates the approved candidate with owner authorization and verifies the actual integration commit. P13 records completion after the Phase acceptance criteria are met.

### 6.2 Project Acceptance (Before Sealing)

- [x] Phase 01 is complete, with retrievable evidence for `AC-01`, `AC-02`, and `AC-03`.
- [x] The Constitution and project quality gates are satisfied, including approval of applicable exceptions.
- [x] Risks affecting current acceptance are closed, or the owner has approved the corresponding scope adjustment.
- [x] Branch cleanup was authorized or the branch retention decision is recorded.
- [x] Both roadmap statuses agree, and the integration branch's cumulative changes against main satisfy approved scope and disclosure boundaries.
- Acceptance conclusion (2026-12-09) — The project owner confirmed that project-level acceptance is complete and allowed it to pass. Phase 01 is marked `done`, and this guide is sealed under [Section 9](#9-seal-both-guide-versions). Evidence includes the independent P7 and P11 reviews, post-merge full verification of merge commit `535301d`, the disclosure boundary check, and retrievable evidence for `AC-01`–`AC-03`. The Phase development branch is retained under the recorded retention decision.

### 6.3 Regression Strategy for the Existing Project

Use the first MVP's fixed shipping-threshold task and the existing `run`, `grade`, and `regrade` commands to verify entry-point and record behavior. Reproduce the official scoring controls with the fixed SWE-bench instance. Use isolated fixtures for the external CLI model and permissions probes. Record the environment and scope of each verified result.

### 6.4 Final PR and Delivery Completion

- [ ] Complete full verification of the integration candidate, including guide updates and any applicable seal commit.
- [ ] With owner authorization, create the single final PR from the integration branch to `main`.
- [ ] Merge to `main` through the approved path and verify the actual merge commit and corresponding evidence.

## 7. Risks and Open Issues

| ID | Risk or Issue | Impact | Mitigation or Handling | Status |
|---|---|---|---|---|
| R1 | Script line endings produced on Windows can affect Linux grading | An environment error may appear in per-instance results | Use LF writes and check the official per-instance result, aggregate, and original test output | Verified for the single-instance controls |
| R2 | Live service and target workspace permissions for the external CLI | G3 depends on actual requests, a returned model identifier, and observed permission effects | Repeat the live service and read-only and writable controls in the selected runtime, then select the CLI | Pending verification |

## 8. Change History

| Version | Date | Public Change Summary and Rationale | Author | Reviewer |
|---|---|---|---|---|
| 0.1.0 | 2026-12-07 | Define the first part's scope, interface ownership, and acceptance, with host-proxied model calls | Codex | Project owner (2026-12-07) |
| 0.1.0 | 2026-12-09 | Phase 01 complete and project acceptance passed; roadmap status written back as `done` and both guides sealed | Project owner | Project owner (2026-12-09) |

## 9. Seal Both Guide Versions

### 9.1 Human Confirmation and Execution

After Section 6.2 passes and the owner confirms sealing, update the status, seal date, and read-only banner of both guides together. Set their local read-only attributes and include the seal commit in the final PR candidate.

Seal record — 2026-12-09: After project acceptance passed, the project owner confirmed the seal. Both guides are `done`, carry the seal banner and date, and have local read-only attributes set; the seal commit ships with the final PR.

### 9.2 Post-Seal Verification

- [x] The seal commit contains both guides with matching status, banners, and dates.
- [x] Both files' local read-only attributes and the final delivery evidence were verified.

Create a new pair of guides for any later revision, replacement, or erratum and explain its relationship to the sealed version.
