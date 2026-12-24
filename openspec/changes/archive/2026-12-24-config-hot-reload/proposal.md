# 提案：配置热加载——L1 数据文件改动即时生效（approval 缓存文件）

## Why

ROADMAP §M2 条目「配置热加载（L1 数据文件改动即时生效，ADR-0016 热插拔语义）」。
现状：所有 L1 数据文件都是「会话启动时读一次」，改动需重启才生效。ADR-0016 owner 裁决
（2026-12-22）把热插拔语义收窄为：热加载新代码 native 不做，**L1 数据文件热加载由配置
系统承载**——本 change 即该条目的落地。

首期收敛在「进程内已有共享缓存代」的文件：`<workspace>/.dilu/approvals.json`。该文件由
宿主启动时装载进 `ApprovalCacheState`（Arc 共享代），此后 decide 全走内存——进程外编辑
（用户手工清理、另一会话批准落盘）在当前会话内**永远不可见**，这是唯一一个「装载后失明」
的 L1 数据文件，也是安全语义上最需要即时生效的一个（用户清空缓存 → 已批准动作必须重新
询问，fail closed 方向）。

## What Changes

- `ApprovalCacheState` 增加 mtime 检查：共享代 `cache()` 取内存快照前，若盘上
  `approvals.json` mtime 比装载时新，则整份重读（mtime 读不到 = 视为文件被删/不可达，
  缓存按损坏口径失效，fail closed）。
- `note_approval` 记账路径同步刷新装载 mtime（写盘后文件必然变新，不能触发下次误重读）。
- 盘上文件变化语义：整份重读 = 外部编辑生效（含删除条目）；外部编辑损坏/未知版本 →
  整份失效 + corrupted 置位 → 后续 decide 全部不命中并审计 approval_cache denied
  （fail closed，与既有损坏语义一致）。
- 审计事件补一行口径：外部变更被检测到时发一条 `approval_cache` 来源的 `reloaded`
  标记事件（记决策与来源，不含命令原文与凭据，与既有审计约束一致）。

## Capabilities

### 修改能力域

- `approval-cache`：ADDED Requirement「缓存文件热加载」——外部编辑（含清空、损坏）
  在同一会话内即时生效；保留全部原有 Requirement 与 Scenario 名。

## Impact

- `crates/dilu-core/src/approval.rs`：`ApprovalCacheState` 增加装载 mtime 字段与
  `refresh_from_disk` 检查；`CachingInterceptor::cache()` 接检查；`note_approval` 刷新 mtime。
- `crates/dilu-core/tests/approval_engine.rs`：新增红测试（外部清空即时生效、外部损坏失效、
  记账后不误重读、mtime 读不到 fail closed）。
- `crates/dilu/src/runtime.rs`：接线不变（宿主已持共享代 Arc）。
- 不改变：缓存键、rank 覆盖、插件停用 invalidate_all、损坏失效语义、持久化格式（version=1）。

## Non-goals

- 不做 AGENTS.md / SKILL.md / MEMORY.md / 技能索引热加载：它们快照进**会话首条 system
  消息**（已 append-only 持久化），会话中途改写与「首条快照」契约冲突（ADR-0017 会话
  交互面），属后续独立 change 评估「下一条消息生效」语义。
- 不做 trust.json / hooks.json 热加载：信任与 hooks 哈希闸是启动时安全锚（fail closed
  特性），运行中放宽违背 Article 2；运行中收紧无收益（进程马上不可用）。
- 不做 audit.json 热加载：审计流语义「永远在线」，无热加载诉求。
- 不做文件系统 watch（notify 等依赖）：mtime 轮询检查足够（每次 decide 一次 stat），
  不为低频编辑引入新依赖（deny.toml 白名单不扩）。
- 不做配置系统通用热加载框架：只有一个文件有此诉求，不为假想需求预建抽象（ponytail 纪律）。
