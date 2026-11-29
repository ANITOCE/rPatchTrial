# 使用说明

[English](usage.en.md)

本文件说明 `rpatchtrial` 的四个入口：Phase 02 的 `run`，以及 Phase 01 的 `grade`、`regrade` 与 `task validate`。内容包括参数、行为、退出码、错误代码和评分记录字段。去敏记录样例见 [`examples/run-record.sample.json`](../examples/run-record.sample.json) 与 [`examples/grade-record.sample.json`](../examples/grade-record.sample.json)，题目与校准补丁见 [`tasks/shipping-threshold/README.md`](../tasks/shipping-threshold/README.md)。

## 1. 前置条件

- Windows 10/11，Rust `1.96.0`（`stable-x86_64-pc-windows-msvc`），Git `2.42` 或更高版本。
- Docker Desktop 已启动，`docker context show` 返回 `desktop-linux`。
- 本地已存在评分镜像 `rust:1.91.1@sha256:867f1d1162913c401378a8504fb17fe2032c760dc316448766f150a130204aad`。评分使用 `--pull=never`，缺失时以 `environment`/`image-unavailable` 失败，不会静默拉取。

```powershell
docker context show
docker image inspect rust:1.91.1@sha256:867f1d1162913c401378a8504fb17fe2032c760dc316448766f150a130204aad --format '{{.Id}} {{.Os}}/{{.Architecture}}'
```

预期输出 `desktop-linux` 与 `sha256:867f… linux/amd64`。

所有路径参数按当前工作目录解析；任务文件内的相对路径按任务文件所在目录解析。

## 2. 快速开始

```powershell
cargo build
pwsh -File scripts/build-sample-repo.ps1
$task = "tasks/shipping-threshold/task.json"
cargo run -- task validate --task $task
cargo run -- grade --task $task --baseline
cargo run -- grade --task $task --candidate tasks/shipping-threshold/patches/reference.patch
```

`build-sample-repo.ps1` 在 `target/sample-repos/shipping-threshold` 重建固定样例仓库，并核对 `task.json` 记录的基线提交。原始基准退出 `1`（`goal-5000` 失败），参考补丁退出 `0`。重建会替换该路径上的整段历史：若目标仓库的 `HEAD` 与 `task.json` 记录的基线不同，脚本默认拒绝执行，必须显式加 `-Force`；因此绑定旧基线的历史记录不会在重建后被当作仍可重判的记录，重判时会得到 `regrade-input`/`baseline-missing`。

## 3. `rpatchtrial task validate`

```text
rpatchtrial task validate --task <task.json> [--json]
```

校验任务记录的结构、题面文件与基准仓库锚点、基准提交可解析性、镜像存在性与平台、评分素材摘要。题面文件必须存在且为普通文件，基准仓库必须为现存本地 Git 仓库的根目录（工作树根或裸仓库），否则记 `task-input`/`anchor-invalid`。成功退出 `0`，失败退出 `2`；不创建容器，不写记录。

`--json` 成功输出：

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

失败输出：

```json
{ "valid": false, "stage": "task-input", "code": "task-parse", "error": "<message>" }
```

## 4. `rpatchtrial grade`

```text
rpatchtrial grade --task <task.json> (--candidate <patch-file> | --baseline)
                  [--records-dir <dir>] [--timeout <seconds>] [--json]
```

| 参数 | 必填 | 说明 |
| --- | --- | --- |
| `--task` | 是 | 任务记录文件。 |
| `--candidate` | 二选一 | 候选补丁文件；内容为空或仅含空白字符时等价于 `--baseline`。 |
| `--baseline` | 二选一 | 无补丁评分，用于原始基准校准。 |
| `--records-dir` | 否 | 记录根目录；默认当前目录下的 `runs`。 |
| `--timeout` | 否 | 覆盖任务定义的评分时限，正整数秒。 |
| `--json` | 否 | stdout 只输出一条 `GradeRecord` JSON。 |

行为：

1. 解析并校验任务输入（含题面文件与基准仓库锚点，锚点不可用记 `task-input`/`anchor-invalid`）；失败退出 `2`，记录 `task-input`（任务未解析时 `task` 与 `checks` 为空）。
2. 校验基准提交存在且被引用包含，在宿主克隆 `git bundle --all` 并确认可检出固定提交（不可检出记 `task-input`/`baseline-unreachable`），再把评分素材复制到暂存目录并以该副本核对摘要，随后校验镜像摘要与平台；均在任何容器创建前完成，失败退出 `2`，记录 `task-input` 或 `environment`。
3. 检查补丁范围；文本声明路径越界退出 `1`，记录 `patch-scope`（`outcome=failed`，不执行检查）。然后在宿主 bundle 克隆中应用候选补丁，按 `git status` 复核实际改动（含未跟踪与被忽略的新文件），越界同样在创建容器前记 `patch-scope`/`path-not-allowed`；宿主应用失败不在此判定，留给容器按 `patch-apply` 处理。容器内应用后仍复核一次工作树；与宿主判定矛盾（容器出现越界路径）时记 `internal`/`internal`，保留真实容器事实与清理结果。
4. 以 `--pull=never --platform linux/amd64` 启动容器（期限 10 秒），以被测身份检查 `/workspace/.ready` 与写权限（探针期限 10 秒）。
5. 从暂存副本复制输入：基准 bundle 与候选补丁复制到 `/inputs`，`/grading` 素材复制到 `/grading`，两类路径不重叠，素材中的同名文件不会覆盖已核对摘要的传输制品（期限 30 秒）。随后以 root 对两个目录递归移除写权限（`chmod -R a-w`），再以被测用户分别验证写入失败、且目录内不存在可写路径（期限 10 秒）。探针自身的工具失败（目录缺失或 `find`/`touch` 不可用或报错）记 `environment`/`materials-not-readonly`，不当作只读通过。任务文件、候选补丁与素材的摘要都来自这些被复制的字节。
6. 在容器内克隆 bundle，检出固定提交并核对 `git rev-parse HEAD`；只有一致时才把实际检出 SHA 写入 `environment.baselineSha`。
7. 应用补丁；无法应用退出 `1`，记录 `patch-apply`（`outcome=failed`，不执行检查）。
8. 把 `grading.resultsPath` 代入 `entrypoint` 的 `{results}` 后执行评分命令，并从同一路径读取结果。评分入口必须退出 `0`；非零退出即使结果完整也退出 `2`，记录 `grading-incomplete`/`entrypoint-nonzero`，保留原始结果但不形成候选结论。
9. 全部检查执行且通过退出 `0`；全部执行且有失败退出 `1`。
10. 无论结果，清理容器（期限 10 秒）并写入新记录。清理失败或超时只追加 `warnings` 与 `cleanup`，不改变主阶段；任务快照、候选补丁快照或逐项结果等必需证据制品无法写入时退出 `70`，不写出 `record.json`；`stdout.log`/`stderr.log` 写入失败只追加警告。记录本身无法写入时同样退出 `70`。

人类可读摘要写入 stdout，诊断写入 stderr。`grade` 成功写出记录后至少输出：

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

阶段错误时 `outcome: error` 并输出 `stage: <stage>`、`code: <code>` 与 `error: <message>`。任务未解析时显示 `task: unknown` 与 `checks: (none)`；任务已解析但检查未执行时各项显示 `not-run`。补丁阶段失败输出 `outcome: failed`、`stage: patch-scope|patch-apply` 与对应 `code`，不显示为 `error`。

同一记录目录使用排他锁；锁冲突时后启动进程写入一条 `internal`/`record-lock-conflict` 空评分记录（`task`、`candidate` 可为 null，`checks` 为空，未尝试清理）并退出 `2`；该记录本身无法写入时退出 `70`。

## 5. `rpatchtrial regrade`

```text
rpatchtrial regrade --record <record-dir>
                    --expect-baseline <sha> --expect-image <sha256>
                    --expect-tests <sha256> [--records-dir <dir>]
                    [--timeout <seconds>] [--json]
```

| 参数 | 必填 | 说明 |
| --- | --- | --- |
| `--record` | 是 | 原记录的规范目录 `<records-dir>/<recordId>`，必须含 `record.json`、`task.json` 与候选快照。 |
| `--expect-baseline` | 是 | 操作者提供的原提交；必须与记录一致。 |
| `--expect-image` | 是 | 操作者提供的镜像摘要；必须与记录一致。 |
| `--expect-tests` | 是 | 操作者提供的评分素材摘要；必须与记录一致。 |
| `--records-dir` | 否 | 新记录根目录；默认当前目录下的 `runs`。 |
| `--timeout` | 否 | 覆盖原任务快照的评分时限。 |
| `--json` | 否 | stdout 只输出一条新 `GradeRecord` JSON。 |

三个 `--expect-*` 均为必填命令行参数；缺失或为空按用法错误退出 `64`，不创建记录。

重判按以下顺序校验：

1. `record.json` 可解析、`schemaVersion=1`、`kind` 为 `grade`/`regrade`，且 `recordId` 与目录叶名一致。
2. `taskSource` 非空，`file`/`baseDir` 为绝对路径且 `baseDir` 存在；任务快照中的相对路径按 `baseDir` 解析。
3. 记录目录中的 `task.json` 存在，字节摘要等于 `taskSource.digest`，且可解析。
4. 任务快照的 `taskId`、`taskVersion`、`baselineCommit`、`imageDigest`、`imagePlatform`、`testsDigest` 与 `record.json` 的 `task` 完全一致。
5. 候选快照与记录一致：`kind=patch` 时 `candidate.patch` 存在且大小、SHA-256 与 `candidate` 一致；`kind=baseline` 时不存在补丁文件。
6. 三项操作者期望值逐项比较。

第 1–6 项任一失败退出 `2`，记录 `regrade-input`（对应 `error.code`），不创建容器。固定输入核对（基准提交可解析且被引用包含、镜像与平台可用、把素材复制到暂存目录后摘要匹配）失败同样记 `regrade-input`；仅 Docker 守护进程不可用记 `environment`/`docker-unavailable`。

校验通过后复用保存的任务与候选执行评分，写入新记录：`kind` 为 `regrade`，`parentRecordId` 指向原 `recordId`，并复制 `taskSource`、任务快照与候选快照。校验过摘要与大小的 `task.json` 与候选补丁字节即新记录写入和容器复制的字节；素材同样先暂存并核对摘要。原记录保持不变，新记录本身可再次重判。原记录中的候选或 `taskSource` 元数据不符合记录 Schema 时（例如 `kind=patch` 却缺少文件名、大小或摘要），不会原样复制：重判按 `candidate-missing`/`candidate-mismatch` 等输入缺失或不匹配处理，新记录中不可用的字段记为 null。

`artifacts.dir` 相对记录目录解析，`"."` 表示记录目录本身；`--record` 只接受规范路径 `<records-dir>/<recordId>`，不能直接把 `artifacts.dir` 当作路径参数。

## 6. 退出码

| 码 | 含义 |
| --- | --- |
| `0` | 评分完成且候选通过（`passed`）。 |
| `1` | 评分完成且候选不通过（`failed`，含 `patch-scope`、`patch-apply` 与检查失败）。 |
| `2` | 阶段错误，未形成候选结论（`error`，含任务输入、环境、超时、漏跑检查、重判输入与内部错误）。 |
| `64` | 命令行用法错误、参数缺失或空值（含重判三项期望值缺失）。 |
| `70` | 记录无法写入等致命错误；此时无有效记录，stderr 必须说明。 |

## 7. 错误代码

| 阶段 | 代码（`error.code`） |
| --- | --- |
| `task-input` | `task-parse`、`task-schema`、`task-unreadable`、`baseline-missing`、`baseline-unreachable`、`image-missing`、`image-platform-mismatch`、`tests-digest-mismatch`、`materials-missing`、`anchor-invalid` |
| `patch-scope` | `path-not-allowed` |
| `patch-apply` | `patch-apply-failed` |
| `environment` | `docker-unavailable`、`image-unavailable`、`image-platform-mismatch`、`container-start-failed`、`readiness-timeout`、`materials-not-readonly`、`materials-copy-failed`、`baseline-checkout-mismatch` |
| `grading-timeout` | `timeout` |
| `grading-incomplete` | `missing-check`、`duplicate-check`、`unknown-check`、`check-order-mismatch`、`malformed-result`、`result-read-timeout`、`entrypoint-nonzero` |
| `regrade-input` | `record-unreadable`、`record-id-mismatch`、`task-source-missing`、`snapshot-missing`、`snapshot-digest-mismatch`、`snapshot-mismatch`、`candidate-missing`、`candidate-mismatch`、`expectation-mismatch`、`baseline-missing`、`baseline-unreachable`、`image-missing`、`image-platform-mismatch`、`tests-digest-mismatch`、`path-unresolved` |
| `internal` | `record-lock-conflict`、`internal` |

`patch-scope` 与 `patch-apply` 是候选失败：`outcome=failed`、退出码 `1`、检查全部未执行，不是阶段错误。其余阶段为阶段错误：`outcome=error`、退出码 `2`，不给出候选结论；`grading-incomplete` 可保留部分或全部已执行结果。

## 8. 评分记录

### 8.1 目录布局

每次评分或重判创建新目录 `<records-dir>/<recordId>`，正常记录包含：

| 文件 | 说明 |
| --- | --- |
| `record.json` | 评分记录主体。 |
| `task.json` | 评分时的任务文件字节快照。 |
| `candidate.patch` | 候选补丁快照；`kind=baseline` 时不存在。 |
| `results.jsonl` | 评分器写出的逐项结果；检查未执行时不存在。 |
| `stdout.log` | 评分入口标准输出。 |
| `stderr.log` | 评分入口标准错误。 |

`recordId` 为 UTC 时间戳 + 任务 ID + 6 位十六进制；任务未解析时任务 ID 记为 `unknown`。

`task.json`（任务已解析时）、`candidate.patch`（`kind=patch` 时）与 `results.jsonl`（已取得逐项结果时）是必需证据制品：任一无法写入即退出 `70`，不写出 `record.json`。`stdout.log` 与 `stderr.log` 为可选制品，写入失败只追加 `warnings`，且 `artifacts` 只记录实际写入成功的文件名。

### 8.2 字段

| 字段 | 说明 |
| --- | --- |
| `schemaVersion` | 固定为 `1`。 |
| `recordId` | 记录目录名。 |
| `kind` | `grade` 或 `regrade`。 |
| `createdAt` | RFC 3339 UTC 时间。 |
| `taskSource` | `{file, baseDir, digest}`：任务文件与基础目录的绝对路径、任务文件字节的 `sha256:` 摘要；不可读时为 null。 |
| `task` | 任务标识快照 `{taskId, taskVersion, baselineCommit, imageReference, imageDigest, imagePlatform, testsDigest}`；任务未解析时为 null。 |
| `candidate` | `{kind, fileName, sha256, bytes}`；`kind=baseline` 时后三项为 null。 |
| `outcome` | `passed`、`failed` 或 `error`。 |
| `stage` | 候选失败或阶段错误所在阶段；通过或普通不通过时为 null。 |
| `checks` | 按 `expectedChecks` 顺序的逐项结果 `{id, kind, executed, status, detail}`；未执行时 `status=null`。 |
| `error` | `{stage, code, message}`；与阶段错误同时出现。 |
| `timing` | `{startedAt, finishedAt, durationMs}`。 |
| `environment` | `{hostOs, dockerContext, dockerServerVersion, imageId, imagePlatform, baselineSha, containerId}`；未查询或未检出时为 null。 |
| `config` | `{timeoutSeconds}`：本次生效的评分时限；任务未解析时为 null。 |
| `cleanup` | `{attempted, containerRemoved, message}`；`attempted=true` 时 `containerRemoved` 必为布尔值，`containerRemoved=false` 时 `warnings` 至少一项。 |
| `artifacts` | `{dir, patch, results, stdout, stderr}`：相对记录目录的文件名，`dir="."` 表示记录目录本身。 |
| `warnings` | 清理失败等非主阶段警告；无警告时为空数组。 |
| `parentRecordId` | 重判时指向原记录；`grade` 为 null。 |

## 9. 样例与校验

[`examples/grade-record.sample.json`](../examples/grade-record.sample.json) 是一次通过的参考补丁评分记录。样例已去敏：`recordId`、时间、路径和容器 ID 为固定占位值，镜像、提交、摘要与逐项结果保留真实值，且不含任何凭据或授权头。

记录的结构规则由 JSON Schema 校验；`checks` 与任务快照 `expectedChecks` 的数量、ID、顺序和 kind 一致性，以及任务快照、候选快照的摘要和大小核对由 CLI 在评分与重判时交叉校验。

## 10. `rpatchtrial run`（Phase 02）

```text
rpatchtrial run --task <task.json> --config <run-config.json>
                [--records-dir <dir>] [--model-script <script.json>] [--json]
```

| 参数 | 必填 | 说明 |
| --- | --- | --- |
| `--task` | 是 | 固定任务记录。 |
| `--config` | 是 | 运行配置；字段见 [`run-config.schema.json`](../specs/002-agent-run-loop/contracts/run-config.schema.json)。 |
| `--records-dir` | 否 | 记录根目录，默认 `runs`；运行记录、评分记录与 `.run.lock` 都在这里。 |
| `--model-script` | 否 | 确定性脚本模型；启用时不需要 API 密钥。 |
| `--json` | 否 | stdout 只输出一条 `RunRecord` JSON。 |

`run` 在 `/workspace/repo` 创建无网络、非 root、`--cap-drop ALL` 的执行容器，从固定基准检出，要求模型通过 `read_file`、`write_file`、`delete_file`、`run_tests`、`commit` 五类工具工作。开发测试命令由配置固定；模型不能覆盖。`commit.paths` 只接受**一个文件的字面路径**；候选是最后一次已确认提交相对固定基准的 Git 差异，未提交改动不会进入候选。

结束原因与退出码：

| 结束原因 | 候选 | 评分 | 退出码 |
| --- | --- | --- | --- |
| `submitted` | 必有 | 必有 | 评分 `passed`→`0`、`failed`→`1`、`error`→`2` |
| `budget-exhausted` | 可有 | 有候选时必有 | 有候选按评分，否则 `3` |
| `ended-without-candidate` | 必无 | 必无 | `3` |
| `input-failure` | 必无 | 必无 | `2` |
| `tool-environment-failure` | 可有 | 有候选时必有 | 有候选按评分，否则 `2` |
| `model-service-error` | 可有 | 有候选时必有 | 有候选按评分，否则 `2` |
| `internal-error` | 可有 | 有候选时必有 | 有候选按评分，否则 `2` |

始终不写记录的用法/配置错误退出 `64`；运行记录或评分记录无法写入退出 `70`。预算耗尽时 `usage.exhausted` 为 `requests` 或 `wall-clock`；到达截止的等值尝试按预算耗尽处理。同一记录的每个 HTTP 尝试都写入 `requests[]`：`turn` 是对话轮次，重试与原尝试同轮次且 `inputDigest`/`feedback` 相同；`feedback[]` 是该次发送消息历史中的全部工具结果，校验时按 `tools[].output` 重算 `feedbackDigest`。`tools[].output` 保存**发给模型的工具结果原文**，它是一个紧凑 JSON 对象 `{"ok","output","truncated","errorCode","exitCode"?,"commitSha"?}`（`commitSha` 只在成功提交时出现，且不受输出上限影响）——状态随正文一起回传，因此"静默成功"与"静默失败"在正文层即可区分；`commitSha` 等结构化事实仍取工具记录字段，不从该文本解析。`usage.wallClockMs` 只计工具循环，未进入循环为 `0`。

运行目录：

| 文件 | 说明 |
| --- | --- |
| `run.json` | 运行记录：任务与配置快照、`usage`、`endReason`、`submission`、`candidate`、`requests`、`tools`、`environment`、`grading`、`error`、`cleanup`、`timing`、`artifacts`、`warnings`。 |
| `task.json` / `task.anchored.json` | 任务原始字节与三个绝对路径锚点版本。 |
| `config.json` | 解析后的运行配置（不含凭据）。 |
| `candidate.patch` | 有候选时的 Git 差异。 |

脚本模型的 `steps` 按每次 HTTP 尝试消费，支持 `content`、`toolCalls`、`error`、`delayMs` 与结构化 `match`（`lastToolOk`、`lastToolErrorCode`、`lastToolExitCode`、`lastToolOutputContains`）。样例见 [`tasks/shipping-threshold/run-config.example.json`](../tasks/shipping-threshold/run-config.example.json) 与 [`fixtures/agent-scripts/`](../tasks/shipping-threshold/fixtures/agent-scripts/)。

### 10.1 重判与恢复

`grading.regradable=true` 时，用运行记录的 `grading.recordId` 精确重判，不按目录时间挑选：

```powershell
rpatchtrial regrade --record runs/<gradeRecordId> `
  --expect-baseline <sha> --expect-image <sha256> --expect-tests <sha256>
```

`regradable=false`（含评分锁冲突记录）时，用运行目录的锚点任务与冻结候选重新评分。执行前 MUST 核对 `task.json` 字节摘要等于 `taskSource.digest`、锚点逐字段一致、补丁大小与摘要一致：

```powershell
rpatchtrial grade --task runs/<runId>/task.anchored.json `
  --candidate runs/<runId>/candidate.patch --records-dir runs
```

该命令生成新的独立评分记录，不建立父引用。选择与 `run.json` 的 `grading.regradableReason` 必须一致；样例见 [`examples/run-record.sample.json`](../examples/run-record.sample.json)。

### 10.2 并发、清理与凭据

- 同一记录根使用 `.run.lock` 串行化；后启动的运行在开始工作前写出 `input-failure`/`internal`/`record-lock-conflict` 记录（零请求、零工具、未创建容器）并退出 `2`。评分沿用 Phase 01 的 `.lock`，与 `.run.lock` 不同。
- 执行容器在评分前移除；只有 `docker inspect` **明确报告不存在**才记 `cleanup.verified=true`。`verified` 与 `containerRemoved` 同真同假；复核未通过只记警告，不改变结束原因或评分结论。
- 容器内工具超时由包装脚本的看门狗标记与同用户进程组探针分别证明；探针只认 stdout 的 `LIVE 0`，任何读取失败或存活进程都按“停止未确认”终止运行。
- 凭据只来自 `config.model.apiKeyEnv` 指向的环境变量；运行记录、日志、stdout/stderr 均不含凭据值。
