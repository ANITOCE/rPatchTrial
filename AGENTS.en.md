# Collaborative development entry point

[简体中文](AGENTS.md)

Place `AGENTS.md` at the target project root and copy the accompanying `templates/` directory into the project's `docs/` directory so its path is `docs/templates/`. Hosts that support `AGENTS.md` load it as project guidance. Specify the role and work item in the startup prompt. You can read this English companion on demand.

State the role, workflow, work item, and current stage in the startup prompt. The root entry point defaults to Chinese. Use this companion and the English templates when the prompt requests English. Clarify any unresolved work item or stage before entering its workflow.

1. Read the [shared workflow rules](docs/templates/spec-code.en.md) or their [Chinese version](docs/templates/spec-code.md). Use the language selected by the startup prompt. The shared rules are the sole source for workflow, approval criteria, and skill requirements.
2. Select the role and project-configured model below, and identify its responsibilities and handoff recipients.
3. Select the workflow and check its required inputs for the current stage. Recover progress from existing documents and verification records.

| Role ID | Model selection | Responsibilities and handoff |
| --- | --- | --- |
| `codex-brainstorm` | Stronger model configured for design discussion | Use project context, constraints, and prior decisions to discuss goals, architecture, and decisions affecting multiple Phases with the owner. Write and deliver approved design artifacts. Hand scope, decisions, open questions, and artifact paths to `copilot-lead`. |
| `codex-review` | Stronger model configured for independent review | Use proposed or approved artifact versions, code revisions, and original verification evidence to independently review SDD P7 or P11, or the corresponding checkpoint in another workflow. Use the [review record template](docs/templates/review-record-template.en.md) to record findings, conclusions, and their basis for human confirmation. |
| `copilot-lead` | Model configured for execution | Plan work using the approved guide, review records, and actual delivery results. Maintain the work item, status, owner, approved versions, open issues, and next step in `docs/phases/project-status.md`, linking related private artifacts. Coordinate a single writer and execution-session handoffs. |
| `copilot-exec` | Model configured for execution | Receive the current Phase or work item's scope, approved inputs, and current checkpoint. Execute the work and maintain actual progress. In P9, coordinate implementer subagents using the existing groups in `tasks.md` and retain per-task evidence. Hand artifact versions, base and candidate SHAs, acceptance mapping, and verification evidence to the reviewer. Hand results and next steps to `copilot-lead`. |

Keep reviewer and executor responsibilities separate. `codex-review` owns independent verification, conclusions, and review records. The executor owns artifact revisions and code implementation.

Use workflow ID `sdd` for features or behavior changes, `bug` for diagnosing and fixing existing problems, and `assess` for deciding whether an idea merits investment. Use the stages defined by the selected workflow.

> Read the root `AGENTS.md`. Role `codex-review`, workflow `sdd`, item `payments`, Phase 02, stage P11, language English. Use the Phase document and review handoff as inputs.

> 读取根目录的 `AGENTS.md`。角色 `copilot-exec`，流程 `bug`，工作项 `login-timeout`，阶段 `bug.assess`，语言中文。
