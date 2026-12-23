# conversation-rewind 提案：对话级回溯（树内分支切换）

## Why

ROADMAP M1 条目（ROADMAP.md:82）：对话级回溯——树内分支切换，原分支保留
（ADR-0017）。`session-fork-export` 已交付树形基建（fork_from / mark_branch /
activate_branch + Ctrl+F 分叉），但用户只能「向前分叉」：分叉后发现走错了分支，
没有入口切回旧分支继续对话——回溯语义停留在存储层，用户不可达。
ADR-0017 定性「回溯 = 切分支，几乎免费」：基建已在，缺的只是用户入口。

## What Changes

- `SessionJournal::user_branch_points()`：活跃分支上全部 user 消息的
  `[(record_id, 预览文本)]` 纯读列表（沿 `message_record_ids` + `messages`
  过滤 Role::User，预览截断 60 字符单行）——回溯目标选择面。
- `SessionJournal::rewind_to(record_id)`：切回指定 user 消息所在的分支点——
  校验目标记录存在且是 user 消息记录，`activate_branch(record_id)` 后
  `mark_branch()` 落显式标记（重开落在新分支，spec「active branch changes」SHALL）。
  原分支记录字节原样保留（宪法 Article 4：回溯是切分支不是删历史）。
- `RuntimeBackend::rewind_conversation()`：TUI 动作包装——取分支点列表，
  回溯到**上一条 user 消息**（除当前最后一条外最近的一条；无更多点时提示），
  毒化走既有 session_error 面。
- `ConversationBackend::rewind_conversation()` trait 默认方法
  （默认 Err 不支持，向后兼容既有 mock/测试后端）+ `supports_session_actions`
  复用为键位拦截开关。
- TUI `Ctrl+R` 键位：空闲可用、busy 拒绝（活跃 turn 不可改历史，与 Ctrl+F/E 同闸）；
  动作响应 notice 展示（turn:false，不进 finish）。

## Non-goals / Out of Scope

- 文件成对回滚（工作区文件副作用回退）——ROADMAP M2 条目，本 change 不碰。
- 交互式分支点选择 UI（列表选择器）——M1 取「上一条 user 消息」单步回溯；
  多步重复按 Ctrl+R 即逐条回退，够用且最小。
- 消息撤回与编辑——ROADMAP M1 独立条目，另立 change。
- 跨分支跳转（切到非祖先兄弟分支的任意 tip）——单步「上一条 user 消息」
  语义已覆盖回溯主诉求；任意分支树 UI 属 M3 触发制范围。

## Impact

- 规格：`openspec/specs/session-rewind/spec.md`（新能力域，3 Requirements）。
- 代码：`crates/dilu/src/runtime.rs`（SessionJournal 2 方法 + RuntimeBackend 1 方法）、
  `crates/dilu/src/tui.rs`（BackendCommand 1 变体 + worker 分支 + 键位）。
- 兼容：trait 默认方法，既有后端零改动；会话文件只追加记录，旧格式零影响。
- 测试：测试先行（红→绿），runtime 集成 + tui 单元。
