# 设计：模型自管理上下文四工具

## 上下文控制句柄

四工具需要「读全量消息 + 追加/移除 overlay」的可变能力，但 `Tool` 的 execute 只拿到
`ToolContext`。复用 `BackgroundTaskTable` 的共享句柄模式：

```rust
pub struct ContextControl {
    inner: Mutex<ContextControlState>,
}
struct ContextControlState {
    message_ids: Vec<String>,      // 全量消息 id（journal 顺序）
    messages: Vec<Message>,        // 全量消息（含被覆盖的）
    overlays: Vec<SummaryOverlay>,
    executor: Option<Arc<dyn SummaryExecutor>>,
}
```

- `AgentLoop::with_context_control(control)`：每次 respond 开始时从 journal
  `load_context()` 重灌快照（journal 是唯一事实源，句柄只是本轮缓存）。
- 工具执行通过 `ToolContext::context_control()` 拿 `&ContextControl`。
- overlay 追加需要写 journal：`ContextControl` 不直接持 journal（避免与
  `&mut journal` 冲突），改为 compress 返回 overlay 载荷，由 `execute_tool`
  调用方（AgentLoop）写盘。**修正**：execute 签名统一拿不到 journal——
  改为 `ContextControl` 持 `Sender<ContextCommand>`？不，最简单做法：
  `ContextControl` 直接持有 journal 的可变引用不可行（生命周期），
  **最终方案**：四工具只操作 `ContextControl` 内存态 + 返回 overlay；
  AgentLoop 在每轮工具循环结束后把 overlay 差量写回 journal（对账式持久化）。
  若进程在工具执行后、写盘前崩溃：overlay 丢失，视图恢复原状，安全（fail closed
  的反面是 fail open，这里宁可丢压缩不丢原文，符合宪法 Article 4）。
  decompress/search/status 纯内存操作，无持久化需求（decompress 的差量同样对账写回）。

## 检索

`context_search` 直接在 `messages` 上做大小写不敏感子串匹配（ASCII lower 比较），
返回 `{message_id, role, snippet}` 最多 20 条。不引依赖。

## 权限

新 `ToolAction::ReadContextControl`，归 Read 类。理由：这些工具只动模型自己的
工作记忆视图，不碰用户文件与进程；overlay 写盘经 journal append（append-only），
无覆盖/删除原始记录的可能。

## 档位与开关

- 默认注册（B 类效率机制，默认全开）；`DILU_CONTEXT_TOOLS=off` 显式关闭
  （对应 ADR-0007「其余档 opt-in」的反向开关，M1 档位体系落地后改为按档自动）。
- 无摘要执行器时 `context_compress` 返回类型化错误，其余三工具照常工作
  （decompress/search/status 不依赖执行器）。

## 被否决的备选

- `ContextControl` 持 journal 引用/通道：生命周期与 `&mut dyn AgentJournal`
  冲突，通道方案引入异步语义复杂度；对账式差量写回最简单且失败方向安全。否决。
- overlay 直接存 `ContextControl` 不落盘：与「overlay 是会话记录的一部分」冲突
  （ADR-0007 非破坏 overlay 存储），自动压缩的 overlay 已落盘，手动压缩必须同口径。否决。
