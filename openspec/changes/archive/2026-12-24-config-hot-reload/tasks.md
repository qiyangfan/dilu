# 任务：配置热加载（config-hot-reload）

## 1. 缓存文件热加载（dilu-core）

- [x] 1.1 `ApprovalCacheState` 增加 `loaded_mtime` 与 `refresh_from_disk()`：
      mtime 未变 → 不动内存；变化 → 整份重读 + 审计 reloaded 标记；
      读不到 → 清空（from_text(None) 空缓存口径）。
- [x] 1.2 `CachingInterceptor::cache()` 共享代路径接 `refresh_from_disk()`；
      `note_approval` 落盘成功后刷新 `loaded_mtime`（防自身写盘触发误重读）。
- [x] 1.3 红测试（先红后绿，红记录见 red-record.md）：
      - 外部清空 approvals.json → 同会话后续请求重新询问（不再命中）；
      - 外部损坏（坏 JSON / 未知版本）→ 缓存整体失效 fail closed + corrupted 置位；
      - note_approval 记账后不触发误重读（刚批准条目仍在、不再问）;
      - 文件被删 → 全部重新询问。

## 2. 审计与规格

- [x] 2.1 外部变更重读发 `approval_cache` 来源 `reloaded` 标记事件（经既有 event_bus 缝）。
- [x] 2.2 specs delta：approval-cache ADDED Requirement「Cache file hot reload」
      （保留全部原有 Requirement 与 Scenario 名）。
- [ ] 2.3 `openspec validate --strict config-hot-reload` 通过（已过）；独立评审通过后归档 +
      ROADMAP 回写。
