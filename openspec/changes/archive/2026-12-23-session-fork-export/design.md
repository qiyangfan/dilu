# session-fork-export 设计

## D1 分叉语义：加记录，不改历史

分叉 = 在树上加一条 parent 指向既有记录的新链。存储层已有全部机制：
`SessionRecord::new(id, Some(parent_id), kind, payload)` + `validate_new_record`
的 MissingParent / DuplicateId / MultipleRoots 校验 + `read_path` 沿 parent
还原分支。`SessionJournal::fork_from(record_id)` 最小实现：

1. 校验 record_id 在索引内（`store.read_path(record_id)` 成功即可）；
2. 后续消息照常 append，parent 链在 fork 后第一条消息处挂到 record_id。

**被否决的备选**：复制记录到新文件做「快照式分叉」——违反 Article 4 同文件
原始树语义且重复存储；树内加链是零拷贝方案。否决。

## D2 活跃分支标记：显式记录优于隐式推断

树形存储允许任意分支并发存在，但会话恢复需要确定「重开后落在哪」。
方案对比：

- **隐式推断（最后一条记录）**：零成本，但分叉后若新分支没接消息，
  tip 仍在旧分支——重开会话回到旧分支，分叉动作等于丢失。否决。
- **显式 branch 标记记录**（采纳）：`agent.branch` kind，payload
  `{"tip": <record-id>}`。标记落盘的是审计痕迹（「活跃分支在何时何点变化」），
  重开还原统一按「末记录祖先链」重建（`read_path(末记录)`）：分叉后续写
  接在分叉点之下，末记录祖先链即活跃分支；未分叉时该链 == 整文件线性重放。
  标记本身也是 append-only 记录，历史可审计。

  （初版按「最近标记的 tip 还原」，被评审 P2-1 否决：标记后继续的消息挂在
  标记记录之下，以标记 tip 裁剪会把标记后的续对话全部裁掉。）

**被否决的备选**：把活跃分支写进 session root payload 的可变字段——root 记录
不可变（append-only），改 root = 违宪。否决。

## D3 fork 后 append 的 parent 接线

`SessionJournal` 现有 `append_message` 以 `last_record_id` 为 parent。
分叉实现：fork_from(record_id) 后把 `last_record_id` 置为 record_id，
此后自然 append 逐条接在新分支上；`messages` / `message_record_ids` /
`overlays` 三个内存面裁剪为 `read_path(record_id)` 还原的分支视图
（overlay 属视图层记录，跨分支语义随 active branch 面裁剪——分叉点前的
overlay 属祖先链保留，分叉点后新分支产生的新 overlay 从空开始积累）。

旧分支记录仍在文件里：`read_path(旧 tip)` 随时可还原（回溯 = 切分支，
ADR-0017 硬语义）。

## D4 导出：纯读派生物

`export_text()` 沿活跃分支 `read_path(active_tip)` 过滤 `agent.message`
记录，格式 `[record-id] role: content`（tool 消息带 tool_call_id）。
导出与 `load_messages` 同一面（原始消息视图；overlay 只影响模型上下文，
不影响呈现——评审 P3-3 修正），保证导出与 TUI transcript 一致；
记录 ID 保留在导出里，作为跨文件引用锚（与 ADR-0013 锚点同思路）。
导出文件 `<session>.export.txt` 覆盖写——派生物可随时重新生成，不适用
Article 4（对象是会话原始记录，不是导出视图）。

**被否决的备选**：导出为 JSON 全量树（含所有分支）——M1 用户诉求是「把对话
带走给人看」，文本沿活跃分支已满足；全树 JSON 导出属归档/迁移工具
（会话迁移链，Article 4 版本化另管）。否决。

## D5 TUI 键位与提示

- `Ctrl+F`：从「最后一条用户消息的记录 ID」分叉。当前 busy 时忽略（活跃 turn
  不可编辑，ADR-0017 硬语义 ④ 同口径）；无用户消息时忽略。
- `Ctrl+E`：导出活跃分支到 `<session>.export.txt`，transcript 提示导出路径。
- 分叉与导出失败（Session 错误 / IO）在 transcript 报错误行，不中断 TUI
  （诊断面 fail-open；会话本体写路径仍 fail closed——fork 的首条 append 若失败，
  journal 已毒化，与会话既有毒化语义一致，TUI 按既有 session_error 路径禁用后端）。

## D6 测试先行面

红先绿后：
1. fork_from 后旧分支记录字节仍在（append-only 证明）；
2. fork 后新消息接在新分支，read_path(new tip) 不含旧分支分叉点后记录；
3. branch 标记重开还原活跃分支；无标记回退主干；
4. export_text 沿活跃分支、含记录 ID、不含凭据（session 文件本无，防回归断言）；
5. runtime 集成：mock 回合 → fork → 续对话 → 导出文件内容断言。
