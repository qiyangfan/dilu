# Tasks: session-fork-export

## 1. SessionJournal 分叉 + 活跃分支 + 导出

- [x] 1.1 红：`fork_from` / `active_branch_tip` / `export_text` 不存在，引用编译失败
      （红记录留档 red-record.md）。
- [x] 1.2 `fork_from(record_id)`：last_record_id 接线到分叉点 + 内存面（messages /
      message_record_ids / overlays）裁剪为 `read_path(record_id)` 分支视图；
      分叉点不存在报错不落盘。测试：旧分支字节原样、新消息接新分支、
      read_path(new tip) 不含被弃尾部（design D3）。
- [x] 1.3 `mark_branch()` + 重开还原：`agent.branch` 记录留痕（payload tip），
      open 一律按末记录祖先链重建（标记后即标记分支及其续写；
      design D2 修订）。测试：标记重开落标记分支；旧会话（无标记）行为不变。
- [x] 1.4 `export_text()`：沿活跃分支 `[record-id] role: content`，
      原始消息视图（与 load_messages 一致），纯读不改会话字节，无凭据（design D4）。
      测试：导出前后会话字节相等；导出含记录 ID；不含密钥串。

## 2. TUI 键位 + workspace 验证 + 评审归档

- [x] 2.1 `Ctrl+F` 分叉（busy 忽略、无用户消息忽略、成功后 transcript 提示）、
      `Ctrl+E` 导出（提示导出路径；失败报错误行不中断）（design D5）。
- [x] 2.2 runtime 集成测试：mock 回合 → fork → 续对话 → 导出内容断言
      （design D6 第 5 条）。
- [x] 2.3 workspace 全量测试 + clippy + fmt + `openspec validate --strict`。
      （workspace 232 passed / 0 failed；clippy -D warnings 0 error；fmt 绿；strict 绿。）
- [x] 2.4 独立评审（append-only 红线 + 旧会话兼容 + 导出无凭据）。
- [ ] 2.5 归档本 change（随首个闭环提交一并处理），ROADMAP M1「会话分叉 / 导出」勾稽回写。
      复评 MERGE（rework-review-output.md）；P2 契约文字已修订，4 个 P3 已修（含
      drain 毒化即时禁用）。
- [x] 2.6 评审返工（review-output.md BLOCK→复评通过 MERGE 附 notes；P2 契约文字已随本条修订）：P1-1 fork 后落 branch 标记 +
      重开统一按末记录祖先链还原（design D2 修订，e2e 断言改全视图精确匹配）；
      P2-2 BackendResponse 增 turn 标记，动作响应不进 finish；
      P2-3 activate_branch 消费 overlay remove；P3 注释/tasks 编号/D4 措辞修正；
      P3-4 补 Ctrl+F/Ctrl+E 键位测试。复评通过后勾掉本行。
