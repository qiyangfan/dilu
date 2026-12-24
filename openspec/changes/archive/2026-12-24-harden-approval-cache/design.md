# Design — harden-approval-cache

## 上下文

审批缓存是权限判定的输入面：命中即免审批。当前实现在
`crates/dilu-core/src/approval.rs` 用 `std::fs::read_to_string` 读
`<workspace>/.dilu/approvals.json`、用 `create_dir_all + std::fs::write` 写回，
存在两类可证实缺陷：

1. **越界读写**：工作区内 `.dilu` 或 `approvals.json` 是指向外部的符号链接时，
   读会读入外部文件内容（缓存条目来源不可信），写会覆盖外部目标字节。
2. **无界读取**：缓存文件大小不受限，超大文件整份读入内存。

审批缓存属于安全面，宪法 Article 2 要求 fail closed：分析不了/不可信的状态一律拒绝，
不猜。文件访问约束沿用 ADR-0013 的目录能力（cap-std `Dir`）与
`crates/dilu-core/src/tools/file.rs::atomic_write` 已有的 create_new + 同目录 rename 模式。

## 决策

### D1：路径合法性 = symlink_metadata 逐级检查（否决：canonicalize 比对前缀）

读与写共用一个判定函数：从 workspace 根开始对 `.dilu`、`.dilu/approvals.json` 各级
做 `symlink_metadata`——任一级是符号链接，或最后一级存在但不是普通文件，即判「越界/不可信」。
`Dir::symlink_metadata` 本身不跟随末组件；判定通过后再用目录能力相对路径打开，解析仍被
内核约束在工作区树内（cap-std `open_dir` 保证不逃出 start 目录）。

被否决：`canonicalize` 后比对前缀——检查与使用是两个操作，符号链接可在检查后被替换
（ADR-0013 已记录同样的否决理由）。

### D2：读 = 限长读，超限即损坏

判定通过后以目录能力打开缓存文件，读最多 `MAX_CACHE_FILE_BYTES = 1 MiB` 字节；
实际大小超过上限（再读仍有数据）按损坏处理，返回空条目 + corrupted 语义，
不拼无界字符串。解析失败/版本不符沿用既有 corrupted 语义。

### D3：persist = 拒绝越界，写法不变语义

`persist_cache` 先走同一判定函数；越界直接返回错误，外部文件字节不变（测试断言）。
合法路径保持既有 `create_dir_all` + 写临时文件 + rename 的原子语义，不加新格式。

### D4：load 语义映射

- 路径越界/符号链接 → 与「文件不可读」相同：corrupted + 审计，进程内条目清空。
- 超限 → 与「格式损坏」相同：corrupted + 审计。
- 主规格 `approval-cache` 的既有 Requirement（分级覆盖、热重载、插件失效）不动；
  delta 只在「持久化与 fail closed」Requirement 下新增两段行为与三个场景。

## 测试

先红后绿（`crates/dilu-core/tests/approval_engine.rs`）：

- `approval_cache_rejects_symlinked_state_directory`：`.dilu` → 外部目录，
  load 无条目、persist 失败、外部 approvals.json 字节不变。
- `approval_cache_rejects_symlinked_cache_file`：`approvals.json` → 外部文件，
  同上断言。
- `approval_cache_rejects_oversized_file`：>1 MiB 缓存文件，load 得 corrupted 空条目。

## Non-goals

- 不改缓存条目格式、分级覆盖、热重载与插件失效逻辑。
- 不给缓存文件加加密或签名（审批缓存不是密钥托管面，宪法 Article 3 不适用）。
- 不做 `.dilu` 目录本身的通用加固（read-zones change 已覆盖读取禁区语义）。
