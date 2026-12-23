# memory-files 设计

## D1 模块位置与形态

`dilu-core/src/memory.rs`：纯路径/守护逻辑 + 三个 `Tool` 实现。
目录常量：项目级 `.dilu/memory/`（相对 workspace 根）；用户级 `~/.dilu/memory/`
（本 change 仅解析与文档化，不接注入）。行数上限常量
`MEMORY_INDEX_LINE_LIMIT: usize = 200`。

## D2 工具形态（对齐既有 Tool trait）

- `MemoryReadTool`：入参 `{"path": "MEMORY.md" | "topics/<name>.md"}`；
  路径白名单校验（拒绝 `..`、绝对路径、`topics/` 外的嵌套），读失败类型化
  `ToolErrorKind::Io`。
- `MemoryWriteTool`：入参 `{"path": "topics/<name>.md", "content": str}`；
  同样白名单；已存在文件先写 `.bak`（写失败即取消并返回错误），再覆盖写。
- `MemoryIndexTool`：入参 `{"content": str}`；先数行（`\n` 计数 + 末行判定），
  超上限拒绝（错误文本含两个数字）；通过后先写 `.bak` 再覆盖 `MEMORY.md`。
- 三个工具的 `AccessClass`：read / write / write（permissions 矩阵既有映射）。

## D3 注入位（与 instructions/skills 同构）

`RuntimeBackend::build` 里 `collect_project_instructions` 之后追加
`memory::load_index(workspace) -> Option<String>`；拼装顺序：
系统提示 → 项目指令 → 技能索引 → 记忆索引。全部缺失时维持现有「纯内置提示」。
首条 system 消息 append-only 快照语义不变（memory 写盘不回灌，spec 已钉）。

## D4 被否决备选

- 让模型直接用 `write_file` 写 `.dilu/memory/`：可行但丢三件事——行数守护、
  `.bak` 回退、路径白名单；且权限矩阵无法区分「记忆写」与「普通写」。否决。
- 记忆写入走 hooks/事件总线：M3 生态面，本条目只需文件语义。否决。

## D5 信任假设（评审补充）

MEMORY.md 与主题文件内容经 `index_section` 逐字注入首条 system 消息，
信任级与项目指令（AGENTS.md）相同：能写工作区文件的进程/模型即能借记忆
文件注入提示。M0–M2 不做内容审计或签名；哈希信任闸（hooks 条目）落地后
可对记忆文件沿用同一机制。用户级 `~/.dilu/memory/` 本 change 只留常量
（`USER_MEMORY_ROOT`），不做解析与注入，跨项目流动属后续 change。

## D6 评审修复记录（2.3）

- P1 通用 `write_file`/`edit_file` 可直写 `.dilu/memory/` 绕过全部守护：
  `file.rs` 新增 `reject_reserved_memory_path`，两个工具在授权前拦截
  `.dilu/memory` 前缀（类型化 InvalidInput），附测试
  `generic_write_and_edit_reject_reserved_memory_paths`。
- P2 `write_direct` 非原子截断窗口：改复用 `file::atomic_write`
  （temp+rename+fsync + symlink 拒绝，`pub(crate)`）。
- P3 `.bak` 名检查挪到 `backup_before_overwrite` 开头；读路径只打开不建
  目录（目录创建只在写路径，附回归测试）；行数守护挪到授权之后（只读档
  先收 AuthorizationDenied）。
