# Design

## Context

参见 proposal.md 与 `specs/context-compression/spec.md`。现有 `dilu-session` 负责 JSONL 事实源；现有核心模型只有消息和模型请求类型，还没有完整上下文装配器、token 预算记账器或统一插件注册表。

## Goals / Non-Goals

**Goals:**

- 让每一层只生成请求视图，不改写原始会话记录。
- 让摘要执行器可替换，并通过 native 能力插件接入。
- 在摘要失败时保持原始上下文可用并有明确停止点。

**Non-Goals:**

- 不补做 ADR-0007 第三、四层或服务端压缩端点。
- 不在本 change 中改写已阻塞的 `dilu-session` 写入实现。
- 不建设公开插件 API 或动态加载。

## Decisions

1. **覆盖层写成独立会话记录。** 用现有 JSONL `SessionRecord` 的 `kind` 区分摘要覆盖层，在 payload 中写独立 overlay 版本、来源记录范围和摘要内容。模型视图沿来源范围换入摘要，磁盘事实记录不动。拒绝重写 JSONL 或只在内存保存覆盖层，因为这两种方式分别违反 append-only 或无法跨重启恢复。
2. **大结果按原文完整外存。** 超过 50,000 字符时，写入 workspace 下的独立结果文件，避免覆盖既有结果；模型请求保留最多 2 KiB 的 UTF-8 安全边界预览和相对路径。复用已有目录能力及文件工具，不引入新的文件系统依赖。小于等于阈值时不写文件。
3. **脚手架必须由创建者显式标记。** 在独立的上下文条目中记录 message 和可选 scaffold 标识；只合并标识相同且内容完全相同的重复条目，普通消息不按文本猜测。清理前后使用同一个可注入 token 计数接口计算预算差，不能用字节数冒充 token 数。单纯按相邻文本去重会误删用户有意重复的内容，因此否决。
4. **摘要失败采用会话级连续失败熔断。** 通过 native 插件契约调用本地摘要执行器；成功后追加版本化 overlay，并附上最近 5 个文件、当前技能和工具定义快照供请求装配。每次连续失败计数加一，成功清零；第三次失败后停止调用并返回原始上下文。没有摘要时不覆盖输入。
5. **集成分成核心接口与应用组合层。** `dilu-core` 定义上下文视图、预算与覆盖层存储 trait，不直接依赖 `dilu-session`。`dilu` 组合层同时依赖 `dilu-core` 和 `dilu-session`，并实现该 trait；会话 crate 不反向依赖核心。由 `ToolResultView` 转成工具消息时把预览和外存路径一并放入消息内容。让核心直接依赖会话 crate 会违反 ADR-0009；把存储适配塞进文件工具则会混合会话与文件职责，均不选。

## Risks / Trade-offs

- [Resolved] `dilu-session` 写入/同步失败后读取过期内存索引的缺陷已由 session 修复解除：失败后写入与读取同时失效（poison），重开文件保留原字节；overlay 持久化随本 change 落地。
- [Resolved] 上下文装配、token 计数与 native 插件注册表已随 `agent-runtime`（`AgentLoop`、`TokenCounter`）与本 change（`prepare_context`、`PluginRegistry`）就绪。
- [Risk] 结果外存文件可能包含敏感工具输出，且写入/同步失败后若清理也失败会留下部分文件。→ 分段写入仅在 `sync_all` 成功后 rename 就位，失败不留可读半文件；路径只在成功后返回。实际请求装配与失败清理仍是未解除的阻塞。
- [Risk] 2 KiB 预览可能截断 UTF-8 字符。→ 按字节限制并回退到最近一个完整 UTF-8 字符边界。

## Migration Plan

没有已发布压缩覆盖层格式。本 change 首次写 overlay 时显式写 `overlay_version = 1`；读取器遇到未知版本应报错并保留原记录。回退只需停止应用 overlay，原会话事实记录不变。session-storage blocker 已解除，实施随本 change 完成。
