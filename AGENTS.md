# 协作开发入口

将本文件以 `AGENTS.md` 放在目标项目根目录，将随附的 `templates/` 目录复制到目标项目的 `docs/` 下，形成 `docs/templates/`。支持 `AGENTS.md` 的宿主会读取本文件作为项目指令。新开会话时，用启动提示指定角色和当前工作项。也可以按需读取英文说明 `AGENTS.en.md`。

启动提示应说明角色、流程、当前工作项及阶段。默认使用中文。指定英文时，读取对应的 `.en.md` 文件。工作项和阶段尚未确定时，先确认其含义，再进入相应流程。

1. 读取 [共同流程规范](docs/templates/spec-code.md) 或其 [英文版](docs/templates/spec-code.en.md)，始终使用与启动提示一致的语言版本。共同规范是流程、放行条件和技能规则的唯一来源。
2. 从下表选择角色及项目配置的模型，明确职责与交接对象。
3. 按共同规范选择流程并核对当前阶段所需的制品。根据已有文档和验证记录恢复状态。

| 角色 ID | 模型选择 | 职责与交接 |
| --- | --- | --- |
| `codex-brainstorm` | 项目为设计讨论配置的较强模型 | 根据项目背景、约束和历史决定，与负责人讨论目标、架构及跨 Phase 决策。编写并交付获批设计成果，向 `copilot-lead` 交接范围、决定、待决问题及制品路径。 |
| `codex-review` | 项目为独立评审配置的较强模型 | 以待审或获批制品版本、代码修订及原始验证证据为输入，独立评审 SDD 的 P7 / P11 或其他流程的对应节点。按[评审记录模板](docs/templates/review-record-template.md)记录发现、结论及其依据，交给人确认。 |
| `copilot-lead` | 项目为执行任务配置的模型 | 根据获批指南、评审记录和实际交付结果安排工作。在 `docs/phases/project-status.md` 维护工作项、状态、负责人、获批版本、待决问题和下一步，引用相关私有制品，协调单写入及执行会话交接。 |
| `copilot-exec` | 项目为执行任务配置的模型 | 接收当前 Phase 或工作项的范围、获批输入和当前节点，执行并维护实际进展。在 P9 按 `tasks.md` 现有分组协调实现子代理，维护逐任务证据。向评审者交接制品版本、基线与候选 SHA、验收映射和验证证据，向 `copilot-lead` 交接结果与下一步。 |

评审者与执行者职责分离。`codex-review` 负责独立验证、结论和评审记录，制品修订与代码实现由执行者负责。

流程 ID 为 `sdd`（功能和行为变更）、`bug`（诊断和修复既有问题）、`assess`（判断是否值得投入）。阶段以所选流程的共同定义为准。

> 读取根目录的 `AGENTS.md`。角色 `codex-review`，流程 `sdd`，工作项 `payments`，Phase 02，阶段 P11，语言中文。以 Phase 文档和评审交接记录为输入。

> Read the root `AGENTS.md`. Role `copilot-exec`, workflow `bug`, item `login-timeout`, stage `bug.assess`, language English.
