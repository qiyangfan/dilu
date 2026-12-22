# 任务

## 1. 工作区接入

- [x] 1.1 将 `dilu-session` 加入 workspace，复用现有 serde 依赖，并用 `cargo metadata --locked --no-deps` 验证。

## 2. 会话记录存储

- [x] 2.1 先写测试，覆盖版本化 JSONL、追加时保留旧字节、父节点校验、分支路径、坏记录、部分写入失败、同步失败、失败后拒绝读取，以及关闭重开；确认新行为在实现前会编译失败。
- [x] 2.2 实现 v1 记录读取、校验、追加和父路径查找；用 `cargo test -p dilu-session --locked` 验证。

## 3. 复核和本地门禁

- [x] 3.1 独立复核追加只增、版本读取和错误处理；按发现补测试和修复。
- [x] 3.2 通过 `cargo clippy -p dilu-session --all-targets --locked -- -D warnings`、`cargo fmt --all -- --check` 和 `openspec validate session-storage --strict`。
- [x] 3.3 等最终 M0 `make check` 全绿后同步主规格、归档 change，并勾稽 ROADMAP 对应项。

## 验收记录

- 测试先红：修复前，编译报 `cannot find function persist_append`，且 `read_all` 返回切片，不能表达 poisoned-store 错误。
- 测试转绿：`cargo test -p dilu-session --locked` 通过 2 个单元测试和 7 个集成测试。部分写入失败后，同一文件重开会报第 1 行格式错误且原字节不变；同步失败后，重开能读回完整记录且原字节不变。
- `cargo clippy -p dilu-session --all-targets --locked -- -D warnings`、`cargo fmt --all -- --check` 和严格 OpenSpec 校验均通过。
- 首轮独立复核要求补真实文件上的失败后重开测试；已补部分写入失败和同步失败两种场景。复核通过，未留代码或规格问题。

## 后续

- 最终 M0 `make check` 全绿后，将规格同步到 `openspec/specs/session-storage/spec.md`，归档 change，并勾稽 ROADMAP。
