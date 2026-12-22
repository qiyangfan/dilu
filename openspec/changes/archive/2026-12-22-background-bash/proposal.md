# Proposal

## Why

M0 的 bash 工具是同步阻塞的：长构建、长测试会把整个 turn 卡死，这是最常见的可用性卡死形态（ADR-0018 排期明确 M0 需要后台化最小形态）。

## What Changes

- Bash 工具输入新增可选 `timeout_seconds`（1–600，缺省 60）；命令超时不杀进程，自动转后台并返回后台任务标识。
- 新增后台任务表承载转后台的进程：保留进程与输出流（完整输出可回查），后台任务不受后续工具调用影响。
- 新增 `background_status` 只读工具：列出全部后台任务或按标识查单个任务，返回运行状态、退出码（已退出时）与已捕获输出。
- 后台任务表通过工具上下文共享；未接入任务表时超时行为保持为类型化错误，不静默改变现有调用方行为。

### Non-goals

- 不实现显式后台化指示、后台任务取消/kill、预算熔断挂钩（M1 与 ADR-0018 后续条目）。
- 不实现完成回调事件总线（BackgroundTaskCompleted，M1）。
- 不实现 PTY 持久终端会话。
- 不改变权限判定：转后台仍是执行类动作，状态查询是只读类动作。

## Capabilities

### New Capabilities

- None.

### Modified Capabilities

- `tools`: bash 超时转后台 + 后台任务状态查询要求。
