# Proposal

## Why

全量代码评审确认审批缓存持久化仍有一处崩溃窗口与两处多写者竞态：`persist_cache`
用 `std::fs::write` 直接整文件覆盖（进程在写入中途崩溃或断电会留下截断的
`approvals.json`，下次装载按损坏处理、全部批准丢失）；`note_approval` 的共享代
路径用「clone 全量 → push → 整体替换回锁」写法，两个线程同时批准会互相覆盖丢
条目，磁盘路径 load→push→persist 在并发下同样丢条目。审批缓存是安全组件，持久
化原子性与并发一致性属于缺陷而非优化。趁评审修复轮一并收口。

## What Changes

- `persist_cache` 改为「同目录独占临时文件 + `rename` 原子替换」，复用仓内已有的
  回滚快照写入模式（`runtime.rs` `write_via_rename` 的 std::fs 等价物），写入中途
  崩溃不再产生截断的缓存文件。
- `note_approval` 共享代路径改为锁内直接 push 单条，去掉「clone 全量再整体替换」，
  消除并发批准丢条目。
- 磁盘持久化路径的「load 全量 → push → persist」保持不变：跨进程并发持久化属
  已知边界，记入 Non-goals（单机单用户场景，两个 dilu 进程同时向同一工作区写
  批准属罕见操作，且丢的是最新一条批准的持久化，不产生错误放行）。
- 行为契约不变：缓存命中/失效/审计事件口径、1 MiB 限长、symlink fail-closed、
  热加载语义全部保持；本 change 只改持久化的实现原子性与共享代一致性。

## Capabilities

### New Capabilities

（无）

### Modified Capabilities

- `specs/approval-cache/spec.md`：MODIFIED「Cache persists per workspace and fails
  closed on corruption」——补充持久化原子性 SHALL（临时文件 + 原子替换）与共享代
  并发批准不丢条目的 SHALL；原 Requirement 的既有 Scenario 全部保留。

## Impact

- 代码：`crates/dilu-core/src/approval.rs`（`persist_cache`、`CachingInterceptor::
  note_approval`）。
- 规格：`openspec/specs/approval-cache/spec.md`（一条 Requirement 的 delta）。
- 无新增依赖（rename 方案用 std::fs 即可）；无对外 CLI/配置变化；无数据迁移。
- 测试：新增并发批准回归测试（多线程同时批准共享代条目不丢）与持久化原子性
  测试（临时文件残留不影响装载）。

## Non-goals

- 不做跨进程/多实例的审批缓存互斥（多 dilu 进程写同一工作区属外部编排问题，
  与会话文件同边界，见 session-storage）。
- 不改缓存键、档位覆盖方向、热加载与损坏语义（已由
  2026-12-24-harden-approval-cache 归档收口）。
- 不动审计事件格式（audit-event-stream 契约不变）。

## 受影响 ADR

- ADR-0015（code-mode 沙箱与审批引擎同一化）：本 change 是审批引擎自身的健壮性
  收口，不改变审批语义。
- ADR-0021（月度安全响应预算）：本缺陷由全量评审发现，按安全组件缺陷修复流程
  处理。
