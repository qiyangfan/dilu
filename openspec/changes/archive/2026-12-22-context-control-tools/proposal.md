# 提案：模型自管理上下文四工具

## Why

宪法 Article 9 把「压缩」列为测试先行域；ADR-0007 决策第 8 条把「模型自管理上下文工具」
定为独立能力：compress / decompress / search_context / status 四工具暴露给模型，
模型自决何时压、压什么，程序只做温和提醒与快超窗硬兜底（后者已由 agent-runtime 的
`context_token_limit` 自动压缩承担）。ROADMAP M0 将该条列入；本 change 补齐 M0
最后一项功能条目。

M0 范围克制：本 change 只做四工具的基础行为（手动 compress / decompress /
search_context / status 操作会话覆盖层），「前沿档默认、其余档 opt-in」的档位接线与
「子会话继承父压缩上下文」属 M1（子代理未实现，无处继承）；记入 Non-goals。

## What Changes

- `dilu-core` 新增四个 native 工具（`tools/context.rs`）：
  - `context_compress`：把指定消息区间（按 message-id）交给摘要执行器，产出
    `SummaryOverlay` 追加落盘；被覆盖的消息从模型视图消失，原文永存。
  - `context_decompress`：按 overlay 唯一标识移除覆盖层（视图恢复原文）。
  - `context_search`：在全部原始消息（含被覆盖的）里做子串检索，返回命中 id 与片段。
  - `context_status`：报告当前消息数、覆盖层数、视图 token 估算。
- 工具需要跨工具共享的可变会话视图状态：`ToolContext` 接入 `ContextControl`
  句柄（`Arc<Mutex<…>>` 形态，与 `BackgroundTaskTable` 同模式），由 `AgentLoop`
  用 journal 的上下文能力构造；无句柄时四工具返回类型化错误。
- `RuntimeConfig` 增加 `DILU_CONTEXT_TOOLS` 开关（`off` 显式关闭；默认开启）。
- 权限归类：四工具只读写会话上下文，不触工作区文件——Read 类动作
  `ReadContextControl`；压缩/解压属于会话视图操作，同样走 Read 类
  （会话视图是模型自己的工作记忆，不是用户数据写路径；原始记录 append-only
  由 journal 层保证）。

## Capabilities

### 修改：tools

- `context_compress` 按源区间产出 overlay 并落盘，视图收窄、原文可检索。
- `context_decompress` 移除覆盖层恢复视图。
- `context_search` 覆盖全部原始消息。
- `context_status` 报告规模与估算。
- 无句柄 / 区间非法 / 熔断打开时返回类型化错误。

## Impact

- 代码：`crates/dilu-core/src/tools/`（新 context.rs + ToolContext 接线）、
  `crates/dilu-core/src/agent.rs`（构造句柄）、`crates/dilu/src/config.rs`（开关）、
  `crates/dilu/src/runtime.rs`（传句柄）。
- 兼容：默认开启，`DILU_CONTEXT_TOOLS=off` 回到现状；无外部契约变化。
- 风险：工具与自动压缩共享同一 overlay 通道——两者叠加通过既有
  `apply_summary_overlays` 校验，天然组合。

## Non-goals

- 前沿档位自动判定与 opt-in UI（M1，随档位体系落地）。
- 子会话继承父压缩上下文（M1，依赖子代理）。
- 程序按增长步长的「温和提醒」（提示工程，M1 一并做）。
