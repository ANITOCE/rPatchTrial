# shipping-threshold 失败夹具

[English](README.en.md)

这些夹具用于验证 US1 的阶段区分与空评分规则。全部命令在仓库根目录执行，并假定已按 T021 生成样例仓库（`pwsh -File scripts/build-sample-repo.ps1`），因此每个夹具都有合法前置条件：任务文件可解析、基线提交与评分素材摘要匹配，只有目标字段或目标阶段被故意破坏。

`task validate` 一列记录 `cargo run -- task validate --task <fixture>` 的预期退出码；`grade` 一列记录 `cargo run -- grade --task <fixture> ...` 的预期结论。

## 补丁夹具

| 夹具 | 合法前置条件 | 目标阶段 / 代码 | `grade` 退出码 |
| --- | --- | --- | --- |
| `applicable.patch` | 只把 `shipping.py` 的门槛比较改为 `>=`，在固定基线上 `git apply --check` 通过 | 无阶段（三项检查全部 pass） | `0` |
| `blank.patch` | 0 字节文件，等价 `--baseline` | 无阶段（`goal-5000` fail） | `1` |
| `not-applicable.patch` | 路径 `shipping.py` 在 `allowedPaths` 内，但上下文与固定基线不符，`git apply` 失败 | `patch-apply` / `patch-apply-failed` | `1` |
| `out-of-scope.patch` | 补丁格式合法，新增 `README.md` | `patch-scope` / `path-not-allowed` | `1` |

补丁夹具与主 `task.json` 搭配使用；`not-applicable` 与 `out-of-scope` 的记录中三项检查全部未执行（`executed=false`），`outcome` 为 `failed`。

## 任务阶段夹具

所有任务夹具与 `fixtures/applicable.patch` 搭配使用（`task.bad-platform.json` 与 `task.malformed.json` 可用 `--baseline`），除目标字段外其余输入与主任务一致。

| 夹具 | 合法前置条件与故意缺陷 | 目标阶段 / 代码 | `grade` 退出码 | `task validate` 退出码 |
| --- | --- | --- | --- | --- |
| `task.bad-image.json` | 结构与素材有效；`image.digest` 改为本地不存在的摘要 | `environment` / `image-unavailable` | `2` | `2` |
| `task.bad-platform.json` | 其余字段有效；`image.platform` 改为 `linux/arm64` | `task-input` / `task-schema` | `2` | `2` |
| `task.malformed.json` | 文件存在但 JSON 被截断 | `task-input` / `task-parse` | `2` | `2` |
| `task.short-timeout.json` | 素材摘要匹配 `slow-grading`；`timeouts.gradingSeconds` 为 `1`，评分脚本先等待 30 秒 | `grading-timeout` / `timeout` | `2` | `0` |
| `task.missing-check.json` | `expectedChecks` 保持三项，`missing-grading` 只输出 `goal-5000` 与 `regression-4999` | `grading-incomplete` / `missing-check` | `2` | `0` |
| `task.duplicate-check.json` | 三项检查全部执行，`duplicate-grading` 重复输出 `goal-5000` | `grading-incomplete` / `duplicate-check` | `2` | `0` |
| `task.exit7.json` | `exit7-grading` 写完整三项结果后退出 `7` | `grading-incomplete` / `entrypoint-nonzero` | `2` | `0` |

说明：

- `task.bad-image.json` 的 `task validate` 由 CLI 的输入校验报告 `task-input` / `image-missing`（退出 `2`）；`grade` 在镜像预检阶段报告 `environment` / `image-unavailable`。
- `task.missing-check.json` 记录中 `regression-5001` 为 `executed=false`；`task.duplicate-check.json` 与 `task.exit7.json` 的记录保留完整三项已执行结果，但均不给出候选结论。
- `task.malformed.json` 的记录 `task` 为 `null`、`checks` 为空数组，`taskSource` 与 `timing` 仍然存在。

## 评分脚本目录

| 目录 | 行为 |
| --- | --- |
| `../grading/` | 主评分脚本：子进程执行三项检查，全部结束后一次写入结果文件并退出 `0`。 |
| `slow-grading/` | 与主脚本相同，但在写入结果前等待 30 秒，用于触发评分时限。 |
| `missing-grading/` | 只输出 `goal-5000` 与 `regression-4999`，用于触发漏跑检查。 |
| `duplicate-grading/` | 输出两次 `goal-5000` 与其余两项，用于触发重复检查。 |
| `exit7-grading/` | 写出完整三项结果后以 `7` 退出，用于触发 `entrypoint-nonzero`。 |

每个目录的 `testsDigest` 都按 `sha256("<relpath>\0<size>\0<fileSha256>\n")` 公式计算并写入对应的 `task.*.json`。

## 复现命令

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
