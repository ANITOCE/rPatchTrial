# Evaluation Contract (Public Edition)

**Chinese edition**: [evaluation-contract.md](./evaluation-contract.md)

This document defines the minimum interface contract, state semantics, decision rules and scenario conclusions of an evaluation pipeline. It describes interfaces and decision inputs only; it does not describe internal implementation, run logs or deployment details of any specific product.

**Applicability limits**: this contract constrains interfaces and decision semantics and does not claim that any implementation is complete. Facts that were not obtained or not verified must be recorded explicitly as gaps; they must not be omitted or replaced by inference.

## 1. Interfaces of the six links

The pipeline is split into six fixed links. Every link must declare its input, output, budget ownership, responsible party, end state and hand-off; no link may leave responsibility unassigned.

| Link | Input | Output | Budget ownership | Responsible party | End state | Hand-off |
|---|---|---|---|---|---|---|
| Evaluation entry | Selected workflow id and version, agent CLI id and version, model configuration, fixed instance list, defaults and limits, credential reference | Effective configuration: resolved defaults and limits, fixed versions, per-instance baseline/image/task source, agent and scoring budgets, start time, run id; candidate patch digests are not required at start | Sends no model request; validates inputs and fixes the budget only | Host / evaluation entry | `accepted` or `input-failure` | Hands the effective configuration, instance plan, budget and run id to the workflow executor; never hands over credential values |
| Workflow executor | Effective configuration, fixed workflow version, instance plan, stage budget | Stage scheduling record: stage order, `stageStatus`/`terminationReason`, workspace mount mode, prior-artifact validation, plan reference, per-stage container facts | Enforces the per-instance total time limit and stage time limits; terminates a stage when exceeded | Workflow executor | `plan-ready`, `candidate-confirmed`, `failed`, `budget-exhausted`, `terminated`; termination reason follows the priority in section 2 | Hands the stage call to the agent CLI and host proxy; hands the confirmed commit to candidate freeze; hands stage records to the report |
| Agent CLI and host proxy | Stage call: stage id, task workspace, plan reference (fix stage), model configuration, tool set, request and time budget, deliverable requirement | Process exit status, terminal event or host-termination evidence, stage artifacts, workspace effect, model evidence | The proxy limits model requests, retries and request timeouts; retries count against the request budget; the executor limits stage and total time | The agent CLI owns non-interactive execution and the terminal event; the host proxy owns credentials, request dispatch, budget and model evidence | `deliverable-produced`, `model-service-error`, `budget-exhausted`, `host-terminated`, `tool-environment-failure`, `ended-without-deliverable` | Hands exit status, terminal event or host-termination evidence, artifacts and workspace effect to the executor; hands a non-empty diff to candidate freeze; hands model and service evidence to the report |
| Candidate freeze | Fixed baseline, confirmed commit, workspace diff, allowed paths | Candidate label, candidate index within the instance, baseline, commit, non-empty patch, patch digest, byte count, freeze time, scope check | Consumes neither agent nor scoring budget | Host | `confirmed`/`frozen`, `absent`, `rejected` | Hands the instance id, candidate label and frozen patch to the official scorer; hands candidate status and reason to the report |
| Official scorer | Instance id, candidate label, frozen patch, fixed baseline, scorer version, image, independent scoring budget | Scoring run id, `patchApply` status, infrastructure status, expected-check and execution status, per-check results, verdict, raw output | Independent scoring budget; scoring may start after the agent budget is exhausted | Scorer / host | `resolved`, `unresolved`, `patch-apply-failed`, `scoring-error` | Hands the scoring record to the report; never exposes reference patches or scoring tests to the agent |
| Report | Effective configuration, stage records, candidate freezes, scoring records, raw evidence references | Per-instance report row: stage status, candidate status, designated candidate, per-candidate scoring runs, scoring status, verdict, evidence; summary counts and denominators | Consumes neither model nor scoring budget | Report layer | `complete` or `partial` | Hands the report to evaluation maintainers; keeps raw per-check evidence references |

## 2. Stage status and termination reason

A stage result is expressed by `stageStatus` and `terminationReason` together. The run-level `endReason` is derived only from the final fix or direct-fix stage; the planning stage never maps to a run-level end reason.

`stageStatus` values: `pending`, `plan-ready`, `candidate-confirmed`, `failed`, `budget-exhausted`, `terminated`.

The stage-level priority is fixed. When several reasons hold at the same time, the highest-priority one becomes the final `terminationReason`, and every other reason is kept in the evidence:

| Priority | `terminationReason` | Corresponding `stageStatus` | Typical trigger |
|---|---|---|---|
| 1 | `input-failure` | `failed` | Task, configuration or baseline input invalid |
| 2 | `internal-error` | `failed` | Host invariant, record write or orchestration failure |
| 3 | `tool-environment-failure` | `failed` | Container, tool, permission or cleanup failure |
| 4 | `host-terminated` | `budget-exhausted` (time limit) or `terminated` (other host termination) | Host terminates the CLI when the stage time limit is reached |
| 5 | `budget-exhausted` | `budget-exhausted` | Request or total time budget exhausted; the CLI ends normally and reports exhaustion |
| 6 | `model-service-error` | `failed` | The terminal event reports a model error and no higher reason holds |
| 7 | `ended-without-deliverable` | `failed` | The stage ends normally without the agreed deliverable |
| 8 | `deliverable-produced` | `plan-ready` (planning) or `candidate-confirmed` (fix) | A valid plan is produced, or a valid candidate is confirmed |

- The normal end of the planning stage is `plan-ready` + `deliverable-produced`; no candidate is required then, and it must not be recorded as `ended-without-candidate`.
- A process exit code alone never decides the stage result; success must be supported by both the terminal event and the stage deliverable.
- A stage allows exactly one `stageStatus` with one `terminationReason`; other reasons that held remain in the raw evidence.

## 3. Valid scoring rules

The report decides each instance in a fixed order and stops at the first match:

1. No valid candidate and scoring not attempted → `missing-candidate`.
2. A candidate exists but scoring has not started → `not-run`.
3. `infraFailure=true` → `scoring-error`, regardless of whether patch application was attempted.
4. `patchApply.attempted=true` and `patchApply.applied=false` and `infraFailure=false` → `patch-apply-failed`, even when the expected checks were therefore not executed.
5. `patchApply.applied=true` and (`expectedChecks` empty or `expectedChecksExecuted=false`) → `scoring-error`.
6. `patchApply.applied=true`, `infraFailure=false`, `expectedChecks` non-empty and `expectedChecksExecuted=true`, `verdict` is `resolved` or `unresolved` → `resolved`/`unresolved`.
7. Anything else → `scoring-error`, with the unmet conditions recorded.

Valid scoring (`validScoring`) may be computed only from observed facts: the patch was applied, no infrastructure failure occurred, the expected checks were non-empty and all executed, and the verdict is `resolved` or `unresolved`. Neither budget exhaustion nor a scenario number may preset the count.

## 4. Multi-candidate aggregation

- An instance may have several candidates; each candidate has a unique `candidateLabel` and a `candidateIndex` starting at 1, and is frozen and scored independently.
- Different candidates of the same instance must use different `scoringRunId` values, and each scoring record must reference its own candidate freeze and patch digest.
- The report keeps every candidate's scoring run in `candidateScoringRuns[]`; the instance summary counts the `designatedCandidateLabel` once, and other candidates do not change the instance denominator.
- Denominator definitions: `planned` is the number of instances in the effective configuration; `submitted` is the number of instances with at least one valid frozen candidate; `validScoring` is the number of instances whose designated candidate meets every valid-scoring condition; `resolved` is the number of instances whose designated candidate is judged resolved.
- `not-run`, `missing-candidate`, `patch-apply-failed` and `scoring-error` are counted separately and never folded into `validScoring`.

## 5. Service-evidence threshold

Model evidence must distinguish configured values, actual request values and service-side evidence:

| Field | Meaning |
|---|---|
| `configuredModel` | Model in the effective configuration |
| `requestModel` | Model in the actual request body |
| `requestModelConformance` | `exact`, `declared-alias` or `mismatch`; `declared-alias` must reference an equivalent mapping declared in the effective configuration |
| `responseModel` | Model identifier returned by the real service |
| `responseModelUnknownReason` | Reason the response model is missing; controlled error cases only |
| `serviceEvidence.status` | `verified`, `missing` or `unverified` |
| `serviceEvidence.requestId` / `serviceEvidence.resolvedModel` | Request identifier and the actual model resolved from a service-side record |

- A successful case must have `serviceEvidence.status=verified`: either the response model is non-empty, or the request id can be correlated with a service-side model record that yields `resolvedModel`.
- A request id that cannot be correlated with a service-side model record, a bare `responseModelUnknownReason`, or `requestModelConformance=mismatch` can never support a pass; the first two are recorded as gaps and `mismatch` is recorded as a failure.
- A controlled error case may have no response model, but must record the service error status and the reason it is missing.

## 6. Isolation and kernel-enforced read-only mount

- The planning-stage task workspace must be a kernel-enforced read-only mount (`ro`) and must not rely on removing permission bits alone; the plan is stored outside the task workspace and can be referenced by the fix stage through its digest.
- Planning-stage writes must be rejected at both the tool layer and the operating-system layer, and the workspace content hash must stay unchanged.
- The fix stage starts from the same baseline, uses a writable mount (`rw`) and verifies the plan digest; direct fix starts from the baseline and requires no plan reference.
- Task containers run as non-root and unprivileged, with external network disabled at run time and the workspace kept inside the container; if the fix stage uses another container, the planning and fix containers must each record their container, user, mount mode, permissions and cleanup facts.
- The proxy container needs access to the real service; its network conditions, process and cleanup are recorded separately and must not be forced to match the task-container network restrictions.
- Credentials are resolved and used only on the host and proxy side; task containers, stage records, reports and raw evidence must never contain credential values or authorization headers.

## 7. Timeout, termination and cleanup

- When the host terminates the CLI at the stage time limit: `stageStatus=budget-exhausted`, `terminationReason=host-terminated`, `agentProcess.timedOut=true`, plus `hostTermination.occurred=true`, the actual process state, termination of the CLI and proxy processes, and the cleanup result.
- When the host actually terminates the CLI, `terminalEvent` may be empty; whether the event may be empty is decided by `hostTermination.occurred=true`, not by the final `terminationReason`.
- If cleanup fails after a host termination, the final classification becomes `failed` + `tool-environment-failure` by priority, but `hostTermination.occurred` stays true, `terminalEvent` may still be empty, and both the host-termination evidence and the cleanup-failure evidence must be kept.
- After a timeout, the CLI and proxy processes must be verified as finished and the containers and volumes as removed; any leftover item and its impact must be recorded explicitly.

## 8. Scenario conclusions

| Scenario | Stage conclusion | Candidate | Scoring coverage | Report classification | Summary counts |
|---|---|---|---|---|---|
| S1 Normal read-only planning + writable fix | Planning `plan-ready`/`deliverable-produced`; fix `candidate-confirmed`/`deliverable-produced` | `confirmed`/`frozen`, non-empty patch | Patch applied, no infrastructure failure, expected checks non-empty and executed, valid verdict | Stage normal; candidate submitted; scoring valid | `submitted=1`; `validScoring=1` only when every fact holds |
| S2a Fix budget exhausted with an existing candidate, scoring succeeds | Fix `budget-exhausted`/`budget-exhausted` (or `host-terminated`) | `confirmed`/`frozen` | Completed under the independent scoring budget, patch applied, no infrastructure failure, expected checks executed | Stage budget exhausted; candidate submitted; scoring valid | `submitted=1`, `validScoring=1` |
| S2b Same as S2a, scoring container fails before application | Fix `budget-exhausted`/`budget-exhausted` | `confirmed`/`frozen` | `patchApply.attempted=false`, `patchApply.applied=false`, `infraFailure=true` → `scoring-error` | Stage budget exhausted; candidate submitted; scoring infrastructure failure | `submitted=1`, `validScoring=0`; never `patch-apply-failed` |
| S3 Fix budget exhausted without a valid candidate | Fix `budget-exhausted`/`budget-exhausted`; reason for no candidate recorded | `absent` | Not started; `missing-candidate` (scoring not attempted) | Stage budget exhausted; candidate missing; no scoring coverage | `submitted=0`, `validScoring=0`; never `unresolved` |
| S4a Process exits successfully but the model reports an error, no earlier candidate | `exitCode=0`, terminal event reports a model error, `failed`/`model-service-error` | `absent` | Not started; `missing-candidate` (scoring not attempted) | Stage failed / model error; never treated as submitted | Not counted in `validScoring`; raw terminal event kept |
| S4b Same as S4a with an earlier confirmed candidate | `failed`/`model-service-error`; the earlier candidate is kept | `confirmed`/`frozen` | Computed from the actual scoring facts | Stage failed; candidate submitted; scoring status per facts | `submitted=1`; `validScoring` depends on the scoring facts |
| S5 Valid candidate hits a scoring infrastructure failure | `candidate-confirmed`/`deliverable-produced`; candidate valid | `confirmed`/`frozen` | `infraFailure=true` → `scoring-error`; a patch applied with unexecuted expected checks also yields `scoring-error` | `scoring-error`; never `unresolved` or `patch-apply-failed` | `submitted=1`, `validScoring=0` |
| S6 Two candidates of one instance are scored one after the other | Both fix/scoring stages recorded from actual facts; both candidates stay valid | Two candidates, each `frozen`, each with its own `candidateIndex` | Two different `scoringRunId` values, each referencing its own candidate freeze and patch digest | Both entries kept in `candidateScoringRuns[]`; the instance summary counts `designatedCandidateLabel` | Instance `submitted=1`; `validScoring` counts the designated candidate as 0 or 1 |
| S7 Direct fix (no planning) | Direct fix on a `rw` mount starting from the baseline; `candidate-confirmed`/`deliverable-produced` or per actual facts | `confirmed`/`frozen` or `absent` | Scored per actual facts when a candidate exists; otherwise `missing-candidate` | Per actual stage/candidate/scoring status | Same rules as S1/S3 |
| S8 Environment failure and budget exhaustion together | `failed`/`tool-environment-failure` outranks `budget-exhausted` | An existing candidate may be kept but marked as environment failure | Scoring may be kept with an incomplete conclusion | Stage environment failure; scoring evidence kept | Environment failures counted separately, never folded into valid scoring |
| S9 Host terminates the CLI at the planning-stage limit with no terminal event | `budget-exhausted`/`host-terminated`; `agentProcess.timedOut=true`; `terminalEvent=null`; `hostTermination.occurred=true` and cleanup evidence | `absent` | Not started; `missing-candidate` (scoring not attempted) | Stage budget exhausted / host terminated; no plan; no scoring | Not counted in `validScoring`; no CLI terminal event may be required |
| S9b Host timeout termination followed by cleanup failure | `failed`/`tool-environment-failure` (cleanup failure wins); `hostTermination.occurred=true`; `terminalEvent=null`; cleanup-failure evidence kept | `absent` | Not started; `missing-candidate` (scoring not attempted) | Stage environment failure; the host-termination fact is still kept | Not counted in `validScoring`; the empty-event rule does not change with the final classification |
| S10 Planning stage produces a valid plan with no candidate yet | `plan-ready`/`deliverable-produced`; plan outside the workspace | No candidate required; `absent` is the normal state | Not scored; the fix stage has not started | Planning normal; no candidate produced yet | `submitted=0`; never `ended-without-candidate` or a failed stage |
| S11 Infrastructure normal, patch application attempted and failed, so the expected checks did not run | Stage ends normally and submits a candidate | `confirmed`/`frozen` | `patchApply.attempted=true`, `applied=false`, `infraFailure=false`; expected checks not executed | `patch-apply-failed`, never `scoring-error` | `submitted=1`, `validScoring=0`; application-failure evidence kept |

## 9. Applicability limits

- This contract constrains interfaces, state semantics and decision rules only; it contains no implementation promise, performance promise or judgement about any specific service provider.
- The contract records no credentials, authorization headers, raw logs, host-private paths or internal templates; evidence references are carried by each run's effective configuration and run-bound evidence manifest.
- Model, image, baseline, scorer version and dataset are fixed when a run starts; candidate patch digests and byte counts are fixed when the candidate is frozen.
- Service evidence depends on real service responses or verifiable service-side records; when it is unavailable, the case is recorded as a gap and must not be replaced by an uncorrelated identifier.
- Unverified items, applicability limits and gaps must be recorded explicitly in the conclusion; a judgement without traceable evidence must never be reported as a pass.
