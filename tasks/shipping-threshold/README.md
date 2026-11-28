# 题目说明：满额包邮门槛（shipping-threshold）

[English](README.en.md)

`shipping-threshold` 是 Phase 01 的固定自建题。`task.json` 固定题面、基准提交、评分镜像、评分素材摘要、预期检查、允许修改的路径和时限；候选只以相对基准的 Git 补丁进入评分，评分侧从固定提交重新创建工作区。题面正文见 [problem.md](problem.md)。

## 1. 题目

`shipping.py` 计算购物车运费（单位：分）。业务规则：小计达到 `5000` 分（含）即免运费，低于门槛收取 `800` 分标准运费。

基线实现用 `subtotal_cents > FREE_SHIPPING_THRESHOLD_CENTS` 判断，导致小计恰好为 `5000` 分时仍收 `800` 分。`repo-src/test_shipping.py` 属于基线，已按业务规则断言 `5000` 分免运费，因此在基线上该开发测试失败。

目标：

- 修正 `shipping_fee_cents`，使小计等于门槛时免运费。
- 只修改实现文件 `shipping.py`；开发测试已按业务规则编写，无需修改。

## 2. 固定输入

| 项 | 值 |
| --- | --- |
| `taskId` / `taskVersion` | `shipping-threshold` / `1.0.0` |
| 基准提交 | `c1ee7f8237998c7008d629ca991e26b7b22b71b5` |
| 评分镜像 | `rust:1.91.1@sha256:867f1d1162913c401378a8504fb17fe2032c760dc316448766f150a130204aad`（`linux/amd64`） |
| 评分素材 | `grading/`，`testsDigest` 为 `sha256:71885da2f83c757cd71d3a4f41ad6989b679bfcee9188339bfa0923841db8ac8` |
| 允许修改 | `shipping.py` |
| 评分时限 | `120` 秒 |
| 容器内工作区 / 工作树 | `/workspace` / `/workspace/repo` |

基线仓库由 [`scripts/build-sample-repo.ps1`](../../scripts/build-sample-repo.ps1) 从 `repo-src/` 确定性重建：固定作者、时间与提交信息，因此每次得到同一提交 SHA。重建替换该路径上的整段历史，若目标仓库 `HEAD` 与 `task.json` 记录的基线不同则需显式 `-Force`，否则绑定旧基线的历史记录将无法继续重判。`testsDigest` 按相对路径排序，对 `grading/` 下每个文件以 `sha256("<relpath>\0<size>\0<fileSha256>\n")` 逐行计算。

## 3. 三项检查

| 检查 | 类型 | 期望 |
| --- | --- | --- |
| `goal-5000` | `goal` | `shipping_fee_cents(5000) == 0` |
| `regression-4999` | `regression` | `shipping_fee_cents(4999) == 800` |
| `regression-5001` | `regression` | `shipping_fee_cents(5001) == 0` |

[`grading/run_checks.py`](grading/run_checks.py) 在容器内的独立子进程中执行三项检查，全部结束后一次性写入结果文件；检查失败只写入 `status: fail`，评分入口仍以 `0` 退出，由结果文件而非退出状态给出逐项结论。

## 4. 校准补丁

| 补丁 | 内容 | 预期 |
| --- | --- | --- |
| [`patches/reference.patch`](patches/reference.patch) | 把边界比较改为 `>= FREE_SHIPPING_THRESHOLD_CENTS` | 三项 `pass`，`outcome: passed`，退出 `0` |
| [`patches/regression-candidate.patch`](patches/regression-candidate.patch) | 把边界写死为 `>= 4999` 的错误修复 | `goal-5000` 与 `regression-5001` 通过，`regression-4999` 失败，`outcome: failed`，退出 `1` |
| [`fixtures/applicable.patch`](fixtures/applicable.patch) | 与参考补丁内容相同的成功路径夹具 | 三项 `pass`，`outcome: passed`，退出 `0` |

参考补丁只修改运费实现；`test_shipping.py` 属于基线，在基线上失败、应用参考补丁后通过。其余失败夹具（空白、不可应用、越界补丁与任务阶段夹具）见 [fixtures/README.md](fixtures/README.md)。

## 5. 目录内容

| 路径 | 说明 |
| --- | --- |
| `task.json` | 任务记录：固定输入、预期检查、允许路径与时限。 |
| `problem.md` | 题面正文。 |
| `repo-src/` | 基线仓库源文件；由脚本复制并提交为固定基线。 |
| `grading/` | 评分素材与评分入口。 |
| `patches/` | 参考补丁与错误候选补丁。 |
| `fixtures/` | 成功/失败补丁与任务阶段夹具。 |

## 6. 复现命令

全部命令在仓库根目录执行，并假定 Docker Desktop 已启动且本地存在固定镜像。

```powershell
pwsh -File scripts/build-sample-repo.ps1
$task = "tasks/shipping-threshold/task.json"
cargo run -- task validate --task $task
cargo run -- grade --task $task --baseline
cargo run -- grade --task $task --candidate tasks/shipping-threshold/patches/reference.patch
cargo run -- grade --task $task --candidate tasks/shipping-threshold/patches/regression-candidate.patch
```

| 命令 | 退出码 | 结论 |
| --- | --- | --- |
| `task validate` | `0` | 任务有效，基线提交、镜像与素材摘要匹配。 |
| `--baseline` | `1` | `outcome: failed`；`goal-5000` 失败，两项回归通过。 |
| `reference.patch` | `0` | `outcome: passed`；三项全部通过。 |
| `regression-candidate.patch` | `1` | `outcome: failed`；`regression-4999` 失败。 |

失败夹具：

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

`blank.patch` 等价于 `--baseline`，退出 `1`；`not-applicable.patch` 记 `patch-apply`/`patch-apply-failed`，退出 `1`；`out-of-scope.patch` 记 `patch-scope`/`path-not-allowed`，退出 `1`；任务阶段夹具分别记 `environment`、`grading-timeout` 与 `grading-incomplete`，退出 `2`。逐项前置条件与目标代码见 [fixtures/README.md](fixtures/README.md)。

## 7. 相关文档

- [使用说明](../../docs/usage.md)：`run`、`grade`、`regrade`、`task validate` 的参数、退出码、错误代码与记录字段。
- [失败夹具](fixtures/README.md)：每个夹具的合法前置条件、目标阶段与代码。
- [去敏评分记录样例](../../examples/grade-record.sample.json)：一次通过的参考补丁评分记录。

## 8. Agent 运行、重判与恢复

`run` 在固定基准上启动脚本模型（或真实模型）完成读、改、测与显式提交，并把候选补丁交给同一套评分器。样例配置见 [`run-config.example.json`](run-config.example.json)，脚本模型见 [`fixtures/agent-scripts/`](fixtures/agent-scripts/)。

```powershell
cargo run -- run --task tasks/shipping-threshold/task.json `
  --config tasks/shipping-threshold/run-config.example.json `
  --model-script tasks/shipping-threshold/fixtures/agent-scripts/fix-and-commit.json --json
```

预期退出 `0`：`fix-and-commit.json` 先读到 `5000` 分测试失败，修改 `shipping.py`，复测通过后提交 `shipping.py`；评分 `goal-5000`、`regression-4999`、`regression-5001` 全部通过，`grading.regradable=true`。

失败与预算场景使用 `fixtures/run-config.budget3.json`、`fixtures/run-config.wallclock1.json`、`fixtures/run-config.missing-test-command.json`、`fixtures/run-config.thinking-enabled.json` 以及 `no-commit.json`、`budget-exhausted.json`、`slow.json`。隔离验收使用 `fixtures/task.probe-checks.json` 与 `isolation-first.json`/`isolation-second.json`：第一轮写标记并读回，评分侧 `PROBE` 行命中为空；第二轮以稳定 `not-found` 结束且无候选。

可重判运行用 `grading.recordId` 精确重判；不可重判运行（含评分锁冲突）用运行目录的 `task.anchored.json` 与 `candidate.patch` 重新评分。恢复前必须核对 `task.json` 摘要、三个绝对锚点字段与补丁大小/摘要；命令与判定顺序见[使用说明第 10 节](../../docs/usage.md#10-rpatchtrial-runphase-02)。

