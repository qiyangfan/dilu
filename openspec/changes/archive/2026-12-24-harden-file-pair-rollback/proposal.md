# Proposal

## Why

同一回合多次改写同一文件时，旧快照会被覆盖，回滚后留下中间版本。回滚还会按会话记录中的路径进行普通文件读写，未经限制的记录可能越出工作区；文件状态读取也发生在工具授权之前。

## What Changes

- 每次文件触达使用独立快照，回滚按相反顺序撤销触达。
- 快照读取放到最终授权通过之后，并通过工作区能力目录读取；不可读取的既有文件明确标记为不可恢复，回滚时保留当前文件。
- 快照保存、读取和恢复均限制在工作区内；临时文件用独占创建，避免符号链接和同名文件碰撞。
- 保留旧会话锚点的读取路径；旧记录没有足够信息时跳过恢复，不猜测文件原先是否存在。

## Non-goals

- 不执行 git 恢复操作，不改会话原始记录和现有确认流程。
- 不改变文件工具的公开参数、权限档位或用户可见成功结果。
- 不扩大快照上限，不增加新依赖。

## Capabilities

### New Capabilities

无。

### Modified Capabilities

- `file-pair-rollback`：每次触达独立保存快照、逆序撤销、限制路径在工作区内，并在原文件状态无法证明时跳过恢复。

## Impact

影响 `crates/dilu-core/src/tools.rs`、`crates/dilu-core/src/agent.rs` 与 `crates/dilu/src/runtime.rs` 的触达收集和恢复实现，以及 `openspec/specs/file-pair-rollback/spec.md`。遵守 ADR-0005 的安全边界与 ADR-0022 的快照/回收站恢复约束；会话锚点新增可选字段，旧记录继续按保守兼容规则读取。
