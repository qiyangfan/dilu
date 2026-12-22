# Tasks

## 1. 测试先行（红）

- [x] 1.1 在 `crates/dilu-core/src/tools/process.rs` 测试模块写入超时转后台、状态查询、无表超时错误、只读档查询四个测试，跑 `cargo test -p dilu-core --locked background` 确认编译失败（红）。
      红证据：`error[E0433]: cannot find type background`、`error[E0599]: ToolContext::with_background_tasks 不存在`。

## 2. 实现

- [x] 2.1 `BackgroundTaskTable` + `BackgroundTask`（新文件 `crates/dilu-core/src/tools/background.rs`）：任务注册、`try_wait` 收割、输出缓冲、按 id 查询。实现注记：运行中不读管道（阻塞读会卡住收割），退出后一次性 `read_to_end` 收干并存回任务，重复查询幂等。
- [x] 2.2 `ToolContext` 接入：`with_background_tasks` builder；`background_status` 工具（Read 类）注册为 native 插件；`AgentLoop::with_background_tasks` 让会话共享同一张表。
- [x] 2.3 BashTool：schema 加 `timeout_seconds`（1–600，缺省 60）；spawn + 轮询；超时转后台返回 `{backgrounded, task_id}`；无表时返回 `CommandTimeout` 类型化错误。

## 3. 验证

- [x] 3.1 四个测试转绿 + 全量 `cargo test --workspace --locked` 通过（125 passed, 0 failed）。
- [x] 3.2 `cargo clippy --workspace --all-targets --locked -- -D warnings` 与 `cargo fmt --all -- --check` 通过。
- [x] 3.3 `openspec validate background-bash --strict` 通过。
- [x] 3.4 app 层集成测试：mock provider 发 bash 超时调用，验证回合正常收尾、工具消息带 `backgrounded`/`task_id` 且会话重放不丢（`bash_timeout_backgrounds_and_session_replays_it`）。

## 4. 收尾

- [x] 4.1 归档 change、ROADMAP 勾稽「bash 后台化最小形态」。
