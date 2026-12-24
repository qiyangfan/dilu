# 提案：回收站删除（AI 删文件可恢复）

## Why

ROADMAP §M2 安全 P0 条目「回收站删除」（立项报告 §安全 P0 清单；对标 MiniMax「回收站式
删除防护：AI 删文件可恢复」）。ADR-0017 已裁决：文件回滚是破坏性操作，走确认 + 回收站
保护，且与回收站删除同批建设（同一快照基建）。

现状：模型没有任何删除文件的工具——删除只能通过 `RunCommand` 执行 `rm`，绕过一切文件
防护（凭据拒读、AST 校验都只覆盖读写编辑路径）。本 change 给模型一个受控删除入口：
删除进回收站（可恢复），而不是真删。

## What Changes

- 新增 `DeleteFileTool`（workspace 相对路径）：删除 = 把文件移入
  `<workspace>/.dilu/trash/<id>/`（保留相对路径结构 + 元信息清单），不是真删。
- 新增 `RestoreFileTool`：从回收站按 id 恢复到原路径（目标已存在时拒绝，防覆盖）。
- 审批类别：两个工具都按执行类（Execute）审批——删除与恢复都是破坏性/能力面操作，
  只读/写档不得调用（权限只减不增）。
- 保留路径守卫复用：`reject_reserved_memory_path`（MEMORY.md 不删）、
  凭据类路径照常拒绝删除 `.git` 等仓库元数据外的敏感文件名单。
- 回收站清单记录：原路径、删除时间（epoch 秒）、文件大小；恢复按清单回原位。
- 审计：删除与恢复各发一条决策审计（经既有 event_bus，不含文件内容）。

## Capabilities

### 新增能力域

- `file-recycle-bin`：AI 删除文件进回收站可恢复；恢复不覆盖既有文件。

## Impact

- `crates/dilu-core/src/tools.rs`：`ToolAction` 增加 `DeleteFile { path }` /
  `RestoreFile { entry }` 两个变体。
- `crates/dilu-core/src/tools/permissions.rs`：access_class 归 Execute。
- `crates/dilu-core/src/tools/file.rs`：两个工具实现 + 回收站移动/恢复逻辑。
- `crates/dilu/src/config.rs`：注册两个工具。
- 文档门禁：tool-docs 强校验自动覆盖（新增工具必须带 description/schema）。
- 不改变：WriteFile/EditFile 既有路径、审批引擎、授权缓存。

## Non-goals

- 不做回收站自动清理/TTL 策略（容量治理后续独立 change）。
- 不做目录递归删除（首版只支持单文件；目录删除走 rm 命令路径，本就有 Execute 审批）。
- 不做会话回溯文件成对回滚（同批另立 change，ADR-0017 第三批；本 change 只铺
  回收站基建）。
- 不做跨 workspace 恢复（回收站属于创建它的 workspace）。
- 不改 rm 命令路径的行为（bash 内 rm 仍走 RunCommand 审批，沙箱拦截由 os-sandbox 承担）。
