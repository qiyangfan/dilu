# Change: project-instructions

## Why

ROADMAP M1 要求「AGENTS.md 项目指令（逐目录发现）+ `.claude` 只读兼容 opt-in（ADR-0003）」。
当前 `AgentLoop` 的系统提示只有内置一句话，项目自身的协作约定（本仓 AGENTS.md 这类）
不会进入模型上下文，模型在真实仓库里拿不到「先读什么、什么不许做」的项目规则。
M1 退出判据含「老项目文件零改动可用」。

## What Changes

- 新增项目指令发现：从 workspace 根向**上**找到仓库边界（`.git`）后，再从仓库根向**下**
  逐目录收集当前文件所在目录路径链上的 `AGENTS.md`（根优先、近者优先拼接）。
- `.claude/CLAUDE.md` 兼容读取：默认**关闭**，`DILU_COMPAT_CLAUDE=1` 开启（opt-in）；
  只读，永不写 `.claude`（ADR-0003：写入别家配置等于替用户做跨工具决定）。
- 永不读用户级目录（`~/.claude`、`~/.codex` 等）；兼容面止于项目内（ADR-0003 红线）。
- 发现的指令文本拼接进系统提示（在内置一句话之后），随首个 system 消息入会话日志
  （append-only 原文永存，宪法 Article 4）。
- 指令文件大小上限 64 KiB/文件，防止巨型文件撑爆上下文；超出截断并注明。

## Impact

-Affected specs: agent-runtime（system 消息组成）、新增 project-instructions 能力域
- Affected code: `dilu-core/src/instructions.rs`（新，纯发现逻辑）、`dilu-core/src/agent.rs`
  （system 组装点）、`dilu`（无改动，AgentLoop 构造已传 workspace）