# Design

## 上下文

ADR-0003 定调：`.agents` 开放标准一等公民、`.claude` 只读兼容 opt-in、永不读用户级目录。
M1 验收要求「老项目文件零改动可用」。`AgentLoop` 目前在 journal 空时写入固定
`SYSTEM_PROMPT` 一句话（agent.rs:21,178-187），这是唯一注入点。

## 关键决策

### D0：纯函数发现 + agent 组装点薄接

`dilu-core/src/instructions.rs` 提供 `collect_project_instructions(workspace) -> String`
纯函数（读文件系统、无网络、无进程）；`AgentLoop::respond` 组装 system 消息时把返回值
拼在内置提示后。不改 journal 格式、不改 provider 层（System 消息已有各适配器投影）。

被否决备选：指令作为独立 user 消息注入——污染对话流且重转义成本高；按轮次动态重读
（文件变化即更新）——会话中途指令突变不可追溯，违反 append-only 原文永存的可复核性，
M1 只在会话首条 system 时快照一次。

### D1：发现算法 = 向上找 `.git`，向下沿链收集

1. 从 workspace 起 `canonicalize` 后向上找最近的有 `.git` 的祖先；找不到就以 workspace 为界。
2. 会话工作目录即 workspace（当前架构 respond 无 per-turn cwd），故路径链 = 仓库根 → workspace
   的每一级目录。
3. 每级依次找 `AGENTS.md`；缺失且 `DILU_COMPAT_CLAUDE=1` 时回退 `.claude/CLAUDE.md`。
4. 拼接顺序：根在前、深在后，空段跳过，段间双换行。

工作区在仓库外或就是仓库根均退化自然（单级）。

### D2：`.claude` 回退每级独立、只读硬保证

opt-in 是全局开关（`DILU_COMPAT_CLAUDE=1`），不做逐目录配置——M1 无真实需求信号。
只读由发现函数只调 `read_to_string` 保证；无写路径经过该模块。用户级目录永不拼接：
算法只遍历仓库内路径，物理上到不了 `~`。

### D3：64 KiB 截断

`collect` 时逐文件截断到 64 KiB 并追加 `\n[truncated]` 标记。理由：指令文件是项目作者
写的，模型上下文是稀缺资源，恶意/失误的超大文件不能拖垮会话；截断标记让模型与用户
都知道内容不完整。

## 测试策略（先红后绿）

- 红记录：`cargo test -p dilu-core instructions::tests` 首跑编译失败
  （`unresolved instructions`），发现函数与测试同批落盘前先确认红。
- 绿记录：tempdir 构造 多级 AGENTS.md / 仅 CLAUDE.md / 无文件 / 非 git / 超大文件
  / opt-in 开关 全分支用例。
- agent 集成：AgentLoop mock provider 断言 system 消息含项目指令文本。
