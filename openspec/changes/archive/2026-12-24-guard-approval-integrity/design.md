# Design

## Context

审批缓存现状（`crates/dilu-core/src/approval.rs`）：

- `persist_cache`（approval.rs:187）在 `cache_state_dir` 逐级检查后用
  `std::fs::create_dir_all` + `std::fs::write` 直接覆盖 `approvals.json`。
  `std::fs::write` = 打开 + 截断 + 写入，中途崩溃留下空/截断文件，下次
  `ApprovalCacheState::load` 按 corrupted 处理，全部批准丢失（fail closed，
  安全方向正确，但用户体验与持久性受损）。
- `note_approval`（approval.rs:443）共享代路径：`cache.entries()`（clone 全量）
  → 本地 push → 整体替换回锁。两个线程并发批准时后写覆盖先写，丢条目。
  磁盘路径：重新 `load` 全量 → push → `persist_cache`，两线程同样互相覆盖
  （丢的是各自最新批准的持久化）。

仓内已有安全写样板：`crates/dilu/src/runtime.rs` `write_via_rename`
（同目录独占临时文件 create_new → 写入 sync → rename 原子替换 → 失败清理），
`atomic_write`（file.rs）同构。本 change 把同一模式引入审批缓存持久化。

## Goals / Non-Goals

**Goals:**
- 持久化原子性：任何时刻盘上的 `approvals.json` 要么完整旧版要么完整新版。
- 共享代并发批准不丢条目。
- 保持既有损坏语义（corrupted → fail closed）与审计口径不变。

**Non-Goals:**
- 跨进程/多实例互斥（见 proposal Non-goals）。
- 缓存格式、键、档位、热加载语义变更。

## Decisions

**D1 — 持久化改为「同目录临时文件 + rename」，不用 `write` 直写，不新增依赖。**
`persist_cache` 在确认 `cache_state_dir` 合法后，用 `OpenOptions
create_new(true)` 在 `.dilu` 内创建 `.approvals-{pid}-{seq}.tmp` 独占临时文件
（16 次重试避撞名，与 runtime.rs 样板一致），写入 + `sync_all` 后
`std::fs::rename` 原子替换目标；任一步失败删除临时文件并返回错误。
被否决备选：
- 「继续 std::fs::write」：崩溃窗口不消除，否决。
- 「引入 cap-fs-ext / tempfile crate」：std::fs 在逐级 symlink 检查后 rename
  已满足需求（rename 不跟随目标 symlink，POSIX 语义），新增依赖违反最小改动，
  否决。

**D2 — 共享代 note_approval 改为锁内 push 单条。**
`cache.entries` 锁内直接 `push`，替代「clone 全量→push→整体替换」。锁持有时间
更短，且不存在覆盖窗口。被否决备选：「保持整体替换、外加专用 mutex 串行化」
——多一把锁、语义与锁内 push 等价，否决。

**D3 — 磁盘路径 load→push→persist 保持，竞态记为已知边界。**
两 dilu 进程并发批准同一工作区时最后 persist 者胜、丢对方最新一条的持久化。
后果是「重启后需重新批准一次」，不产生错误放行（条目只会少不会假）。修复需
跨进程文件锁（fcntl/flock 或锁文件协议），复杂度与收益不成比例，记 Non-goal。
若未来出现多进程常驻同工作区的产品形态，另立 change 处理。

**D4 — 临时文件命名与清理。**
前缀 `.approvals-`（点开头，`search_files` 的隐藏文件语义与 read-zones 策略均
不会把它当普通工作文件索引），内容为合法缓存 JSON 的一部分时也不会被装载——
装载只认固定名 `approvals.json`。写入失败即时清理；崩溃残留的临时文件在下次
`persist_cache` 成功后自然被后续 rename 覆盖不了（名字含 pid+seq 递增），残留
文件无害（不被读、不膨胀缓存），不在读路径清理（避免给读路径加写权限）。

## Risks / Trade-offs

- [rename 在个别平台非原子（网络盘/特殊 FS）] → 仓库目标平台为本地文件系统
  （macOS/Linux/Windows NTFS），rename 均为同目录原子操作；非本地 FS 本就不在
  支持面内。
- [临时文件残留] → 点前缀 + 固定装载名保证不可见不可装载；残留量级为「一次
  崩溃一个」，可接受。
- [锁内 push 拉长临界区一个 Vec::push] → 均摊 O(1)，无锁竞争恶化风险。

## Migration Plan

无数据迁移：新写法产出的文件与旧格式字节兼容（同一 JSON 结构）。回滚 = 还原
两个函数实现，格式不变。

## Open Questions

（无）
