# 任务：读权限差异化——读禁区策略

## 1. 测试先行（红）

- [x] 1.1 红：三条红测试已先行落地并留档，实现后重写为绿
      （read_policy_denies_dilu_reserved_zone / additional_denied_has_no_effect_today /
      corrupted_policy_is_ignored_today；红绿记录见本 change design.md 附录）。
- [x] 1.2 红（dilu 集成）：runtime 构造的 ToolContext 未挂 read_policy 字段——
      实现取「构造期无条件装载」方案（非 Option 字段，四构造路径 + builder
      finish 各一行 ReadPolicy::load），接线天然成立，不再需要集成红测试
      （design D6 偏差已记：spec 的「可选字段 + builder 接线」改为「无条件字段」）。

## 2. 实现

- [x] 2.1 `tools/read_policy.rs`：默认清单（凭据 ∪ `.dilu/**`）、分段 glob
      匹配（`**`/`*`、大小写不敏感）、`.dilu/read-policy.json` 装载
      （mtime 记录 + 每回合重装；损坏/非法 pattern = Poisoned 全拒）。
- [x] 2.2 `ToolContext.read_policy` 字段 + 全构造路径接线（file.rs 执行点：
      read_file/edit_file 拒读 + 审计补记 source=read_policy；search.rs：
      命中即跳过并回 skipped 计数，poison 前置整体拒绝）。
- [x] 2.3 审计不新增 EventKind：复用 authorization_decision（decision=denied，
      source=read_policy），与 credential_policy 同型（design D5）；
      runtime 构造点零改动即生效（构造即装载）。

## 3. 验证与收尾

- [x] 3.1 绿：默认拒 `.dilu/**`、追加清单生效、损坏全拒、热生效
      （read_policy_fix_on_disk_takes_effect_without_restart）、memory 通道
      不受影响、拒读审计事件、搜索 skipped；`cargo test --workspace --locked`
      全绿（210 + 98 + 23 + 10 + 3 + 4 + 12 + 4）；clippy -D warnings 通过。
- [x] 3.2 独立评审（P0-1 归一化绕过 / P1-1 审计口径 / P1-2 搜索场景测试，
      P2 三项补记）→ 全部修复（归一化判定 + 8 条新测试）→
      `openspec validate --strict` 通过 → 归档 2026-12-24-read-zones。
      验证：workspace 428 测试全绿，clippy -D warnings 无告警。
