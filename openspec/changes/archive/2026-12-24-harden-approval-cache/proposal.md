# Proposal

## Why

全量代码评审发现审批缓存读写用的是普通文件 API：`ApprovalCacheState::load` 与
`persist_cache` 直接以 `std::fs` 访问 `<workspace>/.dilu/approvals.json`，既会跟随
工作区内指向外部的符号链接（读到外部文件、写穿到外部目标），也不限制缓存文件大小
（超大文件整份读入内存）。审批缓存是权限判定的输入，属于安全面，必须 fail closed
（宪法 Article 2）；ADR-0013 已确立文件访问应绑定工作区目录能力。

## What Changes

- 缓存读取改为目录能力内的解析：`.dilu` 状态目录或 `approvals.json` 是符号链接、
  或解析后逃出工作区时，整个缓存按损坏处理（无条目、发 corrupted 审计），不读外部内容。
- `persist_cache` 前置同样的越界拒绝：状态目录为符号链接或缓存文件为符号链接时写入失败，
  外部目标字节保持不变。
- 缓存文件读取加 1 MiB 上限；超限按损坏处理，不整份读入内存。
- 补三组回归测试：符号链接状态目录、符号链接缓存文件、超大缓存文件（先红后绿）。

## Capabilities

### New Capabilities

（无——行为收口在既有能力域内。）

### Modified Capabilities

- `approval-cache`: 新增两条要求——缓存状态必须留在工作区内（符号链接与越界路径按损坏
  fail closed，persist 同样拒绝）；缓存文件超过 1 MiB 按损坏处理。既有条目分级、热重载、
  插件失效语义不变。

## Impact

- 代码：`crates/dilu-core/src/approval.rs`（load/persist 路径解析与大小上限）；
  测试：`crates/dilu-core/tests/approval_engine.rs`。
- 兼容：合法布局（`.dilu/approvals.json` 普通文件）行为不变；旧会话/旧缓存无需迁移。
- 参考：ADR-0005（安全底座、fail closed）、ADR-0013（目录能力文件访问）。
