# Design

## Context

代码事实已于 2026-12-27 评审修复批次落地并验证（`make check` 全绿、565 测试通过）：后台委托经参数对象全量捕获继承面（`crates/dilu-core/src/tools/delegate.rs`），后台任务表持有 delegate 段并在状态查询统一展示（`crates/dilu-core/src/tools/background.rs`）。本 change 只把主规格文字对齐到这些已存在的行为，不动代码。

## Goals / Non-Goals

**Goals:**
- 主规格与实现零漂移：归档后任何读规格的人能从文字直接推出 `background_status` 会看到 delegate 条目、后台委托继承面与前台一致。
- 口径精确：完成事件槽与统一任务表是两个并存机制，规格须分别说清各自职责，不再用「独立于进程表」一笔带过。

**Non-Goals:**
- 不给 code_mode 立规格（主规格尚无该能力条目，档位收紧条款随未来 code_mode 规格 change 走）。
- 不补统一事件总线的独立规格域（ADR-0016 已有决策记录，规格域是 M3 议题）。
- 不改任何实现、不新增测试（行为已被既有测试覆盖：delegate.rs seam 测试、background.rs 统一展示测试）。

## Decisions

1. **完成事件槽与任务表「槽管注入、表管状态」双机制并存口径**——改写「独立于 bash 后台进程表」时不是简单删句，而是把两个机制的职责分别写明：槽（`take_completed_events`）服务回合注入且取走即清空；表服务状态可见性（`background_status`/`background_list`）。备选「合并为单一机制」是实现级重构，超出规格同步范围，且现实现已按双机制工作并通过测试。
2. **bash 条目不补 `kind` 字段**——delta 按实现现状写（bash 条目无 `kind`，delegate 条目有 `kind: "delegate"`），不为了对称美而写「将来补字段」的空契约。备选「两类条目统一带 `kind`」会要求改代码，违背本 change 纯规格同步的边界。
3. **继承面用「一致 + 负向禁令」表述而非枚举实现结构**——规格写 SHALL 继承的项与 SHALL NOT 因线程重建缺失，不写参数对象类名等内部结构；档位规则引用既有「权限只减不增」要求，不重复定义。

## Risks / Trade-offs

- [规格措辞比实现更宽（如「符号导航增强器」继承项未来更名）] → 继承项清单写的是能力面而非符号名；实现更名不改行为时无需动规格。
- [「完成态附结果摘要」依赖 `complete_delegate` 被正确调用] → 已有 background.rs 统一展示测试覆盖完成路径，规格不新增验收负担。

## Migration Plan

归档时把两个 delta 合入 `openspec/specs/subagent-delegate/spec.md` 与 `openspec/specs/tools/spec.md`（ADDED 追加、MODIFIED 原文替换），跑 `make check` 确认 `spec-check` 全绿。回滚 = revert 对应提交，无数据迁移。

## Open Questions

（无。）
