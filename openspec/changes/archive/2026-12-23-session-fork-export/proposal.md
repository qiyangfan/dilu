# session-fork-export 提案：会话分叉 / 导出

## Why

ROADMAP M1 条目（ROADMAP.md:75）：会话分叉 / 导出。ADR-0017 把「对话级回溯」定为
M1 第二批能力（树内分支切换，树形存储天然支持，几乎免费），且 btw 旁路提问、
消息撤回与编辑全部复用「会话树兄弟分支」同一套基建（ADR-0017 后果第 2 条）。
dilu-session 存储层已具备树形结构（parent_id + 环检测 + read_path 沿根还原分支），
但运行时没有任何入口能创建兄弟分支或把会话带出去——分叉语义停留在存储层，
用户不可达；导出（把会话树转成可读格式带走）完全没有。

## What Changes

- `SessionJournal::fork_from(message_id)`：从指定消息记录分叉——新分支首条记录的
  parent 指向该消息的记录 ID，后续消息挂在新分支上；原分支字节与记录原样保留
  （宪法 Article 4 原始记录永不删，分叉是加记录不是改历史）。
- `SessionJournal::mark_branch()`：活跃分支变化时落显式标记记录
  （`agent.branch` kind，payload 记当时 tip），留审计痕迹；重开还原统一按
  「末记录祖先链」重建——分叉后续写接在分叉点/标记之下，末记录祖先链即活跃
  分支；无标记时该链 == 树的主干（design D2 修订）。
- `SessionJournal::export_text()`：沿活跃分支 root→tip 输出可读文本
  （`[record-id] role: content`），overlay 只影响呈现视图不进导出原文之外的结构；
  导出是纯读操作，不写任何记录。
- TUI 键位：`Ctrl+F` 在「上一条用户消息处」分叉（分叉后该消息之后的记录不再出现在
  活跃分支），`Ctrl+E` 把活跃分支导出到会话文件同目录的 `<session>.export.txt`
  （覆盖写，导出文件是派生物，可随时重新生成）。
- 导出文件头带元信息行（provider / model / 导出时间），正文不带密钥——会话记录
  本身不含凭据（model-providers 契约），导出延续该口径。

## Non-goals

- 不做任意消息点分叉的 TUI 选择器（M1 只交付「上一条用户消息处」一个入口；
  树内任意点分叉的 API 已就绪，选择器属交互治理后续 change）。
- 不做消息撤回 / 编辑（同树机制但带独立交互语义与缓存警告，ADR-0017 单列条目）。
- 不做 btw 旁路提问（复用本 change 的分叉基建，交互与带回语义另立 change）。
- 不做文件成对回滚（M2 第三批，ADR-0017）。
- 不改 dilu-session 存储格式（parent_id 树结构已存在，`agent.branch` 复用
  现有 record schema，format_version 不变）。

## Impact

- 影响码面：dilu `runtime.rs` SessionJournal 增 fork / active-branch / export 三个
  方法（复用 SessionStore 既有 append + read_path）；`tui.rs` 两个键位与状态提示；
  无 provider / core 内核改动。
- 行为契约：openspec specs/session-fork/spec.md（分叉保原分支、活跃分支标记、
  导出纯读、导出无凭据）。
- 兼容性：纯增量。旧会话文件（无 branch 记录）重开行为不变（活跃分支 = 主干）；
  新记录 kind 对旧版本读取方是未知 kind——现有 load 对未知 kind 已是跳过语义
  （只处理已知 kind），不会拒读。
