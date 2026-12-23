# trace-subscriber 提案：trace 订阅者插件（span JSONL 落盘）

## Why

ROADMAP M1 剩余条目（ROADMAP.md:68）：trace 订阅者插件——工具 / provider / MCP 调用
span 落本地 JSONL，事件 schema 带耗时 / 重试 / 计量字段；span 引用会话树中的任务级
input / output（不复制 payload），默认不上屏；OTLP 远端导出 opt-in（ADR-0016 第 9 条）。
事件总线已由 lifecycle-hooks 交付（SessionStart / PreToolUse / PostToolUse 三点，
span 缝字段随 schema 留足）；本 change 交付第一个纯观测订阅者，让调试 M1 自身的
MCP / 子代理工作有诊断口径可用。

宪法 Article 8 遥测红线直接适用：trace 默认写本地 JSONL（项目内），OTLP 远端导出
opt-in 且显式告知（本 change 只留配置缝，不实现远端导出——无用户显式开启即无外发路径，
默认外发即违规）。span 按引用关联会话树（任务 ID / 消息 ID），不复制 payload；
trace 文件含用户代码与密钥摘要位，永不默认外发。

## What Changes

- 新增 dilu-core 内置订阅者 `TraceSubscriber`：订阅 SessionStart / PreToolUse /
  PostToolUse 事件，逐条落 JSONL（一行一 span）。
- span 字段：时间戳（unix 毫秒）、事件类型、工具名、输入摘要（digest 前缀，
  非原文）、耗时、尝试次数、会话 ID、回合序号。**不复制工具输入输出 payload**——
  完整轨迹在会话 JSONL（宪法 Article 4 原始记录），trace 只存引用（会话文件名 +
  记录序号）。
- 默认关闭（零行为变化）；`.dilu/trace.json` 显式开启（`{"enabled": true}`）。
  开启后写 `.dilu/trace-<pid>.jsonl`。
- 写入走 fail-open：trace 是诊断口径，写失败（磁盘满 / 权限）只丢弃本条并计数，
  不阻断会话（与会话 JSONL 的 fail closed 严格区分——会话是原始记录，trace 不是）。
- provider / MCP 调用 span：本 change 先落工具与生命周期 span（缝已在 schema）；
  provider complete 耗时与 token 计量随 M2 授权缓存/审计流补 emit 点
  （schema 字段 duration_ms / attempt 已留足，补点不改内核结构）。
- OTLP 导出：本 change 不实现。配置 schema 预留 `"export": "none"`（唯一合法值），
  未来任何远端导出值进入即违规提醒（显式 opt-in 另立 change + 宪法 Article 8 走查）。

## Non-goals

- 不实现 OTLP / 任何远端导出（只留配置缝，值域锁死 "none"）。
- 不复制 payload、不落用户代码原文（digest + 引用足够关联会话树）。
- 不上屏：TUI 不展示 trace 粒度（诊断视图按需展开属后续 change）。
- 不做采样 / 环形缓冲策略（本地 JSONL 全量，量级由会话长度决定；采样属 M2 观测治理）。
- 不改审批引擎判定路径（TraceSubscriber 纯观测，不实现 VetoSubscriber）。

## Impact

- 影响码面：dilu-core 新增 `trace.rs`（订阅者 + JSONL sink + 配置解析）；
  dilu runtime 装配（配置存在且 enabled 才挂订阅者）；agent.rs 一行改动
  （PreToolUse emit 先于 veto 判定——原提案「不改 agent.rs」假设有误：PreToolUse
  只有 veto 判定点、没有可复用的 emit 点，评审 P1-1 指出后补上）。
- 行为契约：openspec specs/trace-subscriber/spec.md（默认关闭零行为、开启后逐事件
  一行 JSONL、fail-open 写入、无 payload 复制、无外发路径）。
- 兼容性：纯增量。无 hooks 配置、无 trace 配置的项目零行为变化。
