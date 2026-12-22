# Design

## 现状与问题

`BashTool::execute` 用 `Command::output()` 同步等待到进程退出，无超时；长命令卡死整个 turn。ADR-0018 把「超时自动转后台（不杀进程）+ 状态查询」定为 M0 最小形态。

## 方案对比

- 方案一（选定）：进程内后台任务表。`Command::spawn()` + 轮询 `try_wait()`，超时把 `Child` 连同输出管道移入 `BackgroundTaskTable`（`Arc<Mutex<BTreeMap<u64, BackgroundTask>>>`），`background_status` 工具查表。无新依赖，输出流继续增长可回查，符合 ADR-0018「保留进程组与输出流」。
- 方案二：线程 + channel 每命令一线程等待。同样能做超时，但转后台后 Child 仍需全局表来续命与查询，方案一的表不可省，线程只是多余复杂度。
- 方案三：OS 级进程组 + 信号。为 M2 沙箱域准备的机制，M0 不需要。

## 关键取舍

- **轮询间隔 100ms**：`try_wait` 轮询足够 M0；wait4/async 均需新依赖或 unsafe，不值。
- **无任务表时超时 = 类型化超时错误**：保持现有调用方（tests、探针）行为不变，表由 `ToolContext::with_background_tasks` 显式接入；缺省 `ToolContext::new` 行为不变（等待至进程退出，无超时上限的旧语义收窄为：给了 timeout 且无表时报错）。
- **转后台的输出**：`Stdio::piped()` 的 stdout/stderr 在转后台后继续被表持有，状态查询时增量读入缓冲并保留最近输出全文（M0 不设截断上限；输出体量治理留 M1 事件摘要）。
- **权限**：转后台动作仍是 `RunCommand`（Execute 类）；`background_status` 是 `ReadBackgroundTasks`（Read 类）——只读档也能查询，符合 delta spec 最后一个场景。
- **任务 ID**：表内单调递增 u64，起点 1；同一表内唯一即可，进程重启不复用（表随进程生灭）。
- **非目标边界**：不做 kill、不做回调事件、不做显式后台化参数——都在 M1。

## 测试先行（红）

1. `background_task_records_and_reports_timeout_process`：注册表 + `sleep 5` + timeout 1s → execute 返回 `backgrounded=true`、task_id；进程仍运行（查询 running=true）；等待退出后查询 exit_code。
2. `background_status_lists_and_reports_by_id`：两个后台任务，无参列表含两者；按 id 查单个含输出；未知 id 报 NotFound。
3. `timeout_without_table_returns_typed_error`：无表 + timeout 1s + `sleep 5` → `CommandTimeout` 错误。
4. `status_tool_is_read_only`：ReadOnly 档下 background_status 可用、bash 被拒。
