# 评测契约（公开版）

**英文版**：[evaluation-contract.en.md](./evaluation-contract.en.md)

本文件定义评测链路的最小接口契约、状态语义、判定规则和场景结论。它只描述接口与判定依据，不描述内部实现、运行日志或任何具体产品的部署信息。

**适用限制**：本契约约束接口与判定语义，不声称任何实现已经完成；未取得或未验证的事实必须显式记为缺口，不得省略，也不得用推测替代证据。

## 1. 六个环节的接口

评测链路固定划分为六个环节。每个环节都必须声明输入、输出、预算归属、责任方、结束状态和交接内容，不允许存在未分配责任的环节。

| 环节 | 输入 | 输出 | 预算归属 | 责任方 | 结束状态 | 交接 |
|---|---|---|---|---|---|---|
| 评测入口 | 选定的工作流标识与版本、Agent CLI 标识与版本、模型配置、固定实例清单、默认值与限制、凭据引用 | 生效配置：解析后的默认值与限制、固定版本、实例基线/镜像/任务来源、Agent 与评分预算、启动时间、运行标识；启动时不要求候选补丁摘要 | 不发起模型请求；只校验输入并固定预算 | 宿主 / 评测入口 | `accepted` 或 `input-failure` | 向工作流执行器交付生效配置、实例计划、预算和运行标识；不交付凭据值 |
| 工作流执行器 | 生效配置、固定工作流版本、实例计划、阶段预算 | 阶段调度记录：阶段顺序、`stageStatus`/`terminationReason`、工作区挂载模式、前序产物校验、计划引用、逐阶段容器事实 | 强制执行单实例总时限与阶段时限；超限时终止阶段 | 工作流执行器 | `plan-ready`、`candidate-confirmed`、`failed`、`budget-exhausted`、`terminated`；终止原因按第 2 节优先级 | 向 Agent CLI 与宿主代理交付阶段调用；向候选冻结交付已确认提交；向报告交付阶段记录 |
| Agent CLI 与宿主代理 | 阶段调用：阶段标识、任务工作区、计划引用（修复阶段）、模型配置、工具集、请求与时限预算、交付物要求 | 进程退出状态、末端事件或宿主终止证据、阶段产物、工作区效果、模型证据 | 代理限制模型请求数、重试和请求超时，重试计入请求预算；执行器限制阶段与总时限 | Agent CLI 负责非交互执行与末端事件；宿主代理负责凭据、请求发送、预算和模型证据 | `deliverable-produced`、`model-service-error`、`budget-exhausted`、`host-terminated`、`tool-environment-failure`、`ended-without-deliverable` | 向执行器交付退出状态、末端事件或宿主终止证据、产物和工作区效果；向候选冻结交付非空差异；向报告交付模型证据与服务证据 |
| 候选冻结 | 固定基线、已确认提交、工作区差异、允许路径 | 候选标签、实例内候选序号、基线、提交、非空补丁、补丁摘要、字节数、冻结时间、范围检查 | 不消耗 Agent 或评分预算 | 宿主 | `confirmed`/`frozen`、`absent`、`rejected` | 向官方评分器交付实例标识、候选标签和冻结补丁；向报告交付候选状态与原因 |
| 官方评分器 | 实例标识、候选标签、冻结补丁、固定基线、评分器版本、镜像、独立评分预算 | 评分运行标识、`patchApply` 状态、基础设施状态、预期检查与执行状态、逐题检查、判定、原始输出 | 独立评分预算；Agent 预算耗尽后仍可开始评分 | 评分器 / 宿主 | `resolved`、`unresolved`、`patch-apply-failed`、`scoring-error` | 向报告交付评分记录；不向 Agent 暴露参考补丁或评分测试 |
| 报告 | 生效配置、阶段记录、候选冻结、评分记录、原始证据引用 | 每实例报告行：阶段状态、候选状态、指定候选、各候选评分运行、评分状态、判定、证据；汇总计数与分母 | 不消耗模型或评分预算 | 报告层 | `complete` 或 `partial` | 向评测维护者交付报告；保留逐题原始证据引用 |

## 2. 阶段状态与终止原因

阶段结果由 `stageStatus` 和 `terminationReason` 共同表达，运行级 `endReason` 只在最终修复或直接修复阶段派生，规划阶段不映射运行级结束原因。

`stageStatus` 取值：`pending`、`plan-ready`、`candidate-confirmed`、`failed`、`budget-exhausted`、`terminated`。

阶段级优先级固定，多个原因同时成立时取最高优先级作为最终 `terminationReason`，其余原因全部保留在证据中：

| 优先级 | `terminationReason` | 对应 `stageStatus` | 典型触发 |
|---|---|---|---|
| 1 | `input-failure` | `failed` | 任务、配置或基线输入无效 |
| 2 | `internal-error` | `failed` | 宿主不变量、记录写入或编排失败 |
| 3 | `tool-environment-failure` | `failed` | 容器、工具、权限或清理失败 |
| 4 | `host-terminated` | `budget-exhausted`（时限）或 `terminated`（其他宿主终止） | 宿主在阶段时限到达时终止 CLI |
| 5 | `budget-exhausted` | `budget-exhausted` | 请求或总时限耗尽，CLI 正常结束并报告耗尽 |
| 6 | `model-service-error` | `failed` | 末端事件报告模型错误且无更高原因 |
| 7 | `ended-without-deliverable` | `failed` | 阶段正常结束但没有约定交付物 |
| 8 | `deliverable-produced` | `plan-ready`（规划）或 `candidate-confirmed`（修复） | 产出有效计划，或确认有效候选 |

- 规划阶段的正常终点是 `plan-ready` + `deliverable-produced`，此时不要求候选，不得记为 `ended-without-candidate`。
- 进程退出码不能单独决定阶段结果；成功必须由末端事件和阶段交付物共同支持。
- 同一阶段只允许一个 `stageStatus` 与一个 `terminationReason` 组合；其余成立原因保留在原始证据中。

## 3. 有效评分规则

报告按固定顺序逐题判定，命中即停止：

1. 没有有效候选且未尝试评分 → `missing-candidate`。
2. 有候选但尚未开始评分 → `not-run`。
3. `infraFailure=true` → `scoring-error`，无论补丁是否尝试应用。
4. `patchApply.attempted=true` 且 `patchApply.applied=false` 且 `infraFailure=false` → `patch-apply-failed`，即使预期检查因此未执行。
5. `patchApply.applied=true` 且（`expectedChecks` 为空或 `expectedChecksExecuted=false`）→ `scoring-error`。
6. `patchApply.applied=true`、`infraFailure=false`、`expectedChecks` 非空且 `expectedChecksExecuted=true`、`verdict` 为 `resolved` 或 `unresolved` → `resolved`/`unresolved`。
7. 其他情况 → `scoring-error`，并记录未满足的条件。

有效评分（`validScoring`）只能由已观测事实计算：补丁已应用、无基础设施失败、预期检查非空且全部执行、判定为 `resolved` 或 `unresolved`。预算耗尽或场景编号都不得预设计数。

## 4. 多候选汇总

- 同一实例可以有多个候选；每个候选有唯一 `candidateLabel` 和从 1 开始的 `candidateIndex`，各自独立冻结、独立评分。
- 同一实例的不同候选必须使用不同的 `scoringRunId`，每个评分记录必须引用自己的候选冻结和补丁摘要。
- 报告在 `candidateScoringRuns[]` 中保留每个候选的评分运行；实例汇总只按 `designatedCandidateLabel` 计数一次，其他候选不改变实例分母。
- 分母口径：`planned` 为生效配置中的实例数；`submitted` 为至少有一个有效冻结候选的实例数；`validScoring` 为指定候选满足有效评分全部条件的实例数；`resolved` 为指定候选判定为已解决的实例数。
- `not-run`、`missing-candidate`、`patch-apply-failed`、`scoring-error` 分别计数，不并入 `validScoring`。

## 5. 服务证据门槛

模型证据必须区分配置值、实际请求值和服务侧证据：

| 字段 | 含义 |
|---|---|
| `configuredModel` | 生效配置中的模型 |
| `requestModel` | 实际请求体中的模型 |
| `requestModelConformance` | `exact`、`declared-alias`、`mismatch`；`declared-alias` 必须引用生效配置中的等效映射声明 |
| `responseModel` | 真实服务返回的模型标识 |
| `responseModelUnknownReason` | 响应模型缺失原因，仅用于受控错误用例 |
| `serviceEvidence.status` | `verified`、`missing` 或 `unverified` |
| `serviceEvidence.requestId` / `serviceEvidence.resolvedModel` | 请求标识，以及由服务侧记录解析出的实际模型 |

- 成功用例必须有 `serviceEvidence.status=verified`：响应模型非空，或请求标识能关联到服务侧模型记录并给出 `resolvedModel`。
- 仅有无法关联服务侧模型记录的请求 ID、仅有 `responseModelUnknownReason`，或 `requestModelConformance=mismatch`，都不能作为通过依据；前两者记为缺口，`mismatch` 记为失败。
- 受控错误用例可以没有响应模型，但必须记录服务错误状态和缺失原因。

## 6. 隔离与内核只读挂载

- 规划阶段的任务工作区必须是内核强制的只读挂载（`ro`），不能只依赖移除权限位；计划保存在任务工作区之外，并可被修复阶段按摘要引用。
- 规划阶段的写入必须在工具层和操作系统层都被拒绝，且工作区内容前后哈希一致。
- 修复阶段从同一基线启动，使用可写挂载（`rw`），并校验计划摘要；直接修复从基线开始，不要求计划引用。
- 任务容器以非 root、非特权方式运行，运行期关闭外部网络，工作区保留在容器内；若修复阶段另起容器，必须分别记录规划与修复阶段的容器、用户、挂载模式、权限和清理事实。
- 代理容器需要访问真实服务，其网络条件、进程和清理单独记录，不套用任务容器的网络限制。
- 凭据只在宿主与代理侧解析和使用；任务容器、阶段记录、报告和原始证据都不得包含凭据值或授权头。

## 7. 超时、终止与清理

- 宿主在阶段时限到达时终止 CLI：`stageStatus=budget-exhausted`、`terminationReason=host-terminated`、`agentProcess.timedOut=true`，并记录 `hostTermination.occurred=true`、实际进程状态、CLI 与代理进程终止以及清理结果。
- 宿主实际终止时 `terminalEvent` 可以为空，事件是否可空由 `hostTermination.occurred=true` 决定，而不是由最终 `terminationReason` 决定。
- 宿主终止后清理失败时，最终分类按优先级变为 `failed` + `tool-environment-failure`，但 `hostTermination.occurred` 仍为真、`terminalEvent` 仍可为空，且宿主终止证据与清理失败证据都必须保留。
- 超时后必须验证 CLI 与代理进程已结束、容器与卷已移除；未清理项及其影响必须显式记录。

## 8. 场景结论

| 场景 | 阶段结论 | 候选 | 评分覆盖 | 报告分类 | 汇总计数 |
|---|---|---|---|---|---|
| S1 正常只读规划 + 可写修复 | 规划 `plan-ready`/`deliverable-produced`；修复 `candidate-confirmed`/`deliverable-produced` | `confirmed`/`frozen`，补丁非空 | 补丁已应用、无基础设施失败、预期检查非空且已执行、判定有效 | 阶段正常；候选已提交；评分有效 | `submitted=1`；事实全部成立时 `validScoring=1` |
| S2a 修复预算耗尽，已有候选，评分成功 | 修复 `budget-exhausted`/`budget-exhausted`（或 `host-terminated`） | `confirmed`/`frozen` | 独立评分预算下完成，补丁已应用、无基础设施失败、预期检查已执行 | 阶段预算耗尽；候选已提交；评分有效 | `submitted=1`、`validScoring=1` |
| S2b 同 S2a，评分容器在应用前失败 | 修复 `budget-exhausted`/`budget-exhausted` | `confirmed`/`frozen` | `patchApply.attempted=false`、`patchApply.applied=false`、`infraFailure=true` → `scoring-error` | 阶段预算耗尽；候选已提交；评分基础设施失败 | `submitted=1`、`validScoring=0`；不得归为 `patch-apply-failed` |
| S3 修复预算耗尽，无有效候选 | 修复 `budget-exhausted`/`budget-exhausted`；记录无候选原因 | `absent` | 不开始；`missing-candidate`/`not-run` | 阶段预算耗尽；候选缺失；无评分覆盖 | `submitted=0`、`validScoring=0`；不得出现 `unresolved` |
| S4a 进程退出成功但模型报错，无此前候选 | `exitCode=0`、末端事件为模型错误、`failed`/`model-service-error` | `absent` | 不开始；`missing-candidate`/`not-run` | 阶段失败/模型错误；不得判为已提交 | 不计入 `validScoring`；保留原始末端事件 |
| S4b 同 S4a，此前已有确认候选 | `failed`/`model-service-error`；此前候选保留 | `confirmed`/`frozen` | 按实际评分事实计算 | 阶段失败；候选已提交；评分状态按事实 | `submitted=1`；`validScoring` 取决于评分事实 |
| S5 有效候选遭遇评分基础设施失败 | `candidate-confirmed`/`deliverable-produced`；候选有效 | `confirmed`/`frozen` | `infraFailure=true` → `scoring-error`；补丁已应用但预期检查未执行同样归 `scoring-error` | `scoring-error`；不得记为 `unresolved` 或 `patch-apply-failed` | `submitted=1`、`validScoring=0` |
| S6 同一实例先后评分两个候选 | 两次修复/评分阶段均按实际记录；候选各自有效 | 两个候选，各自 `frozen`，各有 `candidateIndex` | 两个不同 `scoringRunId`，各自引用自己的候选冻结和补丁摘要 | 保留 `candidateScoringRuns[]` 两条；实例汇总按 `designatedCandidateLabel` 计数 | 实例 `submitted=1`；`validScoring` 只按指定候选计 0/1 |
| S7 直接修复（无规划） | 直接修复 `rw` 挂载，从基线开始；`candidate-confirmed`/`deliverable-produced` 或按实际 | `confirmed`/`frozen` 或 `absent` | 有候选则按实际评分；无候选则 `missing-candidate` | 按实际阶段/候选/评分状态 | 与 S1/S3 相同规则 |
| S8 环境失败与预算耗尽同时出现 | `failed`/`tool-environment-failure` 优先于 `budget-exhausted` | 已有候选可保留但标注环境失败 | 评分可保留但结论标注不完全 | 阶段环境失败；评分证据保留 | 环境失败单独计数，不并入有效评分 |
| S9 宿主在规划阶段时限到达时终止 CLI，无末端事件 | `budget-exhausted`/`host-terminated`；`agentProcess.timedOut=true`；`terminalEvent=null`；`hostTermination.occurred=true` 和清理证据 | `absent` | 不开始；`missing-candidate`/`not-run` | 阶段预算耗尽/宿主终止；无计划；无评分 | 不计入 `validScoring`；不得要求 CLI 末端事件 |
| S9b 宿主超时终止且随后清理失败 | `failed`/`tool-environment-failure`（清理失败优先）；`hostTermination.occurred=true`；`terminalEvent=null`；保留清理失败证据 | `absent` | 不开始；`missing-candidate`/`not-run` | 阶段环境失败；宿主终止事实仍保留 | 不计入 `validScoring`；事件可空规则不因最终分类改变 |
| S10 规划阶段正常产出有效计划，尚无候选 | `plan-ready`/`deliverable-produced`；计划在工作区外 | 不要求候选；`absent` 是正常状态 | 不评分；尚未进入修复 | 规划正常；候选尚未产生 | `submitted=0`；不得记为 `ended-without-candidate` 或阶段失败 |
| S11 基础设施正常，补丁尝试应用但失败，预期检查因此未执行 | 阶段正常结束并提交候选 | `confirmed`/`frozen` | `patchApply.attempted=true`、`applied=false`、`infraFailure=false`；预期检查未执行 | `patch-apply-failed`，不得归为 `scoring-error` | `submitted=1`、`validScoring=0`；保留应用失败证据 |

## 9. 适用限制

- 本契约只约束接口、状态语义与判定规则，不包含实现承诺、性能承诺或对任何具体服务提供方的评价。
- 契约不记录凭据、授权头、原始日志、宿主私有路径或内部模板；证据引用由每次运行的生效配置和按运行绑定的证据清单承担。
- 模型、镜像、基线、评分器版本和数据集的固定要求在运行开始时生效；候选补丁摘要与字节数在候选冻结时固定。
- 服务证据依赖真实服务返回或可核验的服务侧记录；未取得时记为缺口，不得用无法关联的标识替代。
- 未验证项、适用范围限制和缺口必须在结论中显式记录；没有可回查证据的判断不得记为通过。
