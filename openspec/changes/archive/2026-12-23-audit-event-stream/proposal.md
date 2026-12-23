# 提案：审计决策事件流（audit-event-stream）

## 为什么

ROADMAP M2 安全专项 + ADR-0016 第 9 条：观测三口径同源不同消费者——会话 JSONL
（留痕）、审计（安全口径，记决策，永远在线）、trace（诊断口径，可关）。
审计记「决策」不记「调用」（决策 + 来源 + 目标 + 命令摘要），JSONL 导出可接 SIEM，
是企业安全的关键缺口（技术附录 §四：竞品空档）。ADR-0018 M2 条目要求后台任务
生命周期事件进审计流。trace-subscriber change 遗留的 provider/MCP span emit 点
随本 change 一并补齐（同一事件总线的 emit 点扩展）。

## 变更内容

1. `dilu-core` 事件总线扩展 `EventKind`：新增审计决策事件
   `AuthorizationDecision`（授权判定：动作 + 决策 + 决策来源）与后台任务生命周期
   `BackgroundTaskStarted` / `BackgroundTaskExited`（ADR-0018）。
   事件只含摘要（动作类型、路径/命令 SHA-256 前缀 digest、决策、来源），
   不含命令原文与凭据。
2. emit 点接线：`run_authorized` / `read_authorized` 判定后发射授权决策事件
   （来源 = `application_tier` / `hook_veto`）；后台任务 insert / 收割退出时发射
   生命周期事件（runtime 持有总线，经 BackgroundTaskTable 注入）。
3. 新增审计订阅者 `dilu-core/src/audit.rs`：与 trace 同构的 JSONL 落盘
   （`.dilu/audit-<pid>.jsonl`），但三点语义差异：
   - **永远在线**：无配置文件即启用（默认拒绝写不出审计文件时 fail closed 上报，
     不静默）；`enabled` 不可关——安全口径不提供关闭开关。
   - 写入 fail-open 同 trace（审计丢条记警告，不阻断会话）。
   - OTLP 配置缝值域锁死 `"none"`（与 trace 一致，宪法 Article 8 遥测红线）。
4. provider 完成 / MCP 调用 span emit 点补齐：`ProviderCompleted` 事件
   （模型、耗时、token 用量摘要）与 MCP 调用走既有 Pre/PostToolUse 通道
   （McpCall 已有 ToolAction；provider 完成点在 agent 回合内 emit），
   trace 与审计订阅者同时受益。

## Non-goals

- 不做 OTLP/远端导出实现（配置缝锁死 `none`；远端导出属后续独立 change，
  需显式告知与 opt-in 设计）。
- 不做 SIEM 对接格式适配（JSONL 行格式即交付物）。
- 不做审计文件轮转/压缩（M2 规模单文件追加足够；记录为后续增强）。
- 不复制工具输入输出 payload 原文（宪法 Article 4 + digest 摘要口径沿用）。
- hook 执行本身不经审计流（hooks 属 M2 沙箱审批面，另行任务）。

## 影响面

- `dilu-core/src/events.rs`：EventKind 增 4 个变体 + 对应构造函数与 JSON 视图。
- `dilu-core/src/tools.rs`：`run_authorized`/`read_authorized` 发射决策事件
  （ToolContext 需持有事件总线引用或发射回调缝）。
- `dilu-core/src/tools/background.rs`：insert/收割点发射生命周期事件。
- `dilu-core/src/agent.rs`：provider 完成点 emit。
- 新文件 `dilu-core/src/audit.rs` + `dilu/src/runtime.rs` 组装段挂载审计订阅者。
- trace-subscriber spec 不改（其 Requirement 不受影响）；新增 audit-event-stream
  能力域 spec。

## 验收

- 测试先行（审计属安全域）：先红（决策事件未发射/审计订阅者不存在）后绿。
- 审计默认开启：无配置文件的会话产生 `.dilu/audit-*.jsonl`，含授权决策行。
- 决策来源字段区分应用层档位判定与 hook 否决。
- 后台任务启动/退出在审计流各留一行。
- `make check` 全绿。
