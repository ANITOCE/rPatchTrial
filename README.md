# rPatchTrial

[English](README.en.md)

rPatchTrial 用固定的缺陷任务和独立验收环境衡量代码 Agent 的修复效果。开发者可以审阅改动、工具反馈和评分，确认失败发生在哪一步，并在相同的任务输入下比较 Agent 策略。Windows 原生 Rust CLI 交付两段能力：候选只以 Git 补丁传入，评分在本地 Docker Linux 容器的干净工作区中从固定提交重新开始并写出可复核的逐项记录；`run` 让真实模型在独立执行容器中读取、修改和测试代码并显式提交，完整记录模型请求、工具反馈、预算与结束原因。

## 当前范围

- 已完成（Phase 01）：固定任务 `shipping-threshold`、`grade`/`regrade`/`task validate` 三个 CLI 入口、参考与错误候选校准、失败夹具、评分记录与重判。
- 已完成（Phase 02）：`run` 入口驱动的真实模型 Agent 闭环——执行容器与工具循环、完整运行记录及其不变量、执行与评分工作区隔离、预算与异常结束分类、重判与锚点恢复。两个 Phase 均已标记 `done` 并通过项目级验收，随整体 PR [#2](https://github.com/ANITOCE/rPatchTrial/pull/2) 提交 `main`。
- 开发指南已封存（`first-mvp` `0.3.0`），后续迭代另建指南并注明替代关系。
- 更后续迭代：官方 SWE-bench 接入、额外模型服务与批量编排。

## 前置条件

- Windows 10/11，Rust `1.96.0`（见 `rust-toolchain.toml`），Git `2.42` 或更高版本。
- Docker Desktop 已启动，`docker context show` 返回 `desktop-linux`，本地存在评分镜像 `rust:1.91.1@sha256:867f1d1162913c401378a8504fb17fe2032c760dc316448766f150a130204aad`。评分使用 `--pull=never`，不会静默拉取。

## 快速开始

```powershell
cargo build
pwsh -File scripts/build-sample-repo.ps1
$task = "tasks/shipping-threshold/task.json"
cargo run -- task validate --task $task
cargo run -- grade --task $task --baseline
cargo run -- grade --task $task --candidate tasks/shipping-threshold/patches/reference.patch
```

原始基准退出 `1`，参考补丁退出 `0`；每次运行在 `runs/<recordId>` 写入评分记录。

## 文档

- [开发指南（已封存）](docs/plan/first-mvp-guide.md)：路线图、各阶段状态、验收标准与封存记录（[English](docs/plan/first-mvp-guide.en.md)）。
- [使用说明](docs/usage.md)：`run`、`grade`、`regrade`、`task validate` 的参数、退出码、错误代码与记录字段（[English](docs/usage.en.md)）。
- [题目说明](tasks/shipping-threshold/README.md)：题面、固定输入、三项检查、参考/错误补丁与复现命令（[English](tasks/shipping-threshold/README.en.md)）。
- [题面正文](tasks/shipping-threshold/problem.md)。
- [失败夹具](tasks/shipping-threshold/fixtures/README.md)：目标阶段、错误代码与合法前置条件。
- [去敏评分记录样例](examples/grade-record.sample.json)。
- [去敏运行记录样例](examples/run-record.sample.json)：`run` 产出的完整记录，工具正文即模型可见的 JSON，五处宿主路径已去敏。

## 目录结构

| 路径 | 说明 |
| --- | --- |
| `Cargo.toml`、`rust-toolchain.toml` | Rust 工程与固定工具链。 |
| `src/` | CLI、任务校验、评分编排、Docker 与 Git 调用、记录模型。 |
| `tests/` | 单元、集成与 `#[ignore]` 真实容器测试。 |
| `tasks/shipping-threshold/` | 固定题目、评分素材、补丁与夹具。 |
| `scripts/build-sample-repo.ps1` | 确定性重建样例基线仓库。 |
| `docs/usage.md` | 使用说明。 |
| `examples/grade-record.sample.json`、`examples/run-record.sample.json` | 去敏的评分记录与运行记录样例。 |
| `runs/` | 本地评分记录目录，不进入版本库。 |

## 质量检查

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

需要 Docker 与固定镜像的真实容器测试：

```powershell
cargo test -- --ignored --nocapture
```

## 说明

- 评分记录的 `taskSource`、任务快照、逐项结果与日志用于复核固定输入和失败阶段。
- 凭据与授权头永不写入 stdout、stderr 或记录。评分不读取模型服务凭据；`run` 只从运行配置指定的环境变量读取模型凭据，不落盘。
- `runs/` 为本地记录目录，已加入 `.gitignore`。

## License

MIT，见 [LICENSE](LICENSE)。
