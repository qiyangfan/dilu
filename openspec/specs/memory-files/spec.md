# memory-files Specification

## Purpose

长期记忆最小形态的能力域（ADR-0008 二修）：MEMORY.md 索引 + 主题文件，
会话启动注入索引，模型经 memory 工具自编辑；原文只增不改，保留路径拦截。

## Requirements

### Requirement: 记忆目录布局

系统 SHALL 使用扁平文件布局存放长期记忆：项目级为 `<workspace>/.dilu/memory/`
下的 `MEMORY.md` 索引与 `topics/` 主题文件；用户级为 `~/.dilu/memory/`，
仅在显式配置时启用。记忆文件为普通 Markdown，系统 SHALL NOT 引入向量库、
知识图或其他二进制存储。

#### Scenario: 首次使用无记忆目录

- **WHEN** 会话启动且记忆目录不存在
- **THEN** 不注入任何记忆内容，会话正常启动，首次写记忆时自动创建目录

### Requirement: 索引行数守护

MEMORY.md 索引 SHALL 有行数上限（默认 200 行）；写入超出上限时系统 SHALL 拒绝
并返回确定性错误文本（含当前行数与上限），SHALL NOT 截断既有内容。
主题文件正文不受该守护约束。

#### Scenario: 索引超行数被拒

- **WHEN** 模型请求把 MEMORY.md 写成超过 200 行
- **THEN** 写入被拒绝，错误文本含「行数 201 超过上限 200」类确定性提示

### Requirement: 覆盖写留可回退副本

记忆主题文件被覆盖写之前，系统 SHALL 把既有内容另存为同目录 `<文件名>.bak`
副本（仅一层，不做多版本）；副本写入失败时 SHALL 取消本次覆盖并返回错误。
删除类操作不在本能力域。

#### Scenario: 覆盖写前留副本

- **WHEN** 模型覆盖写已存在的主题文件
- **THEN** 旧内容出现在 `<文件名>.bak`，新内容生效

### Requirement: 记忆工具权限映射

`memory_read` SHALL 映射为读类动作；`memory_write` 与 `memory_index` SHALL 映射为
写类动作（WorkspaceWrite 及以上可用）。只读档会话 SHALL 拒绝两个写工具，
拒绝行为与既有三档权限矩阵一致。

#### Scenario: 只读档拒绝写记忆

- **WHEN** 只读档会话调用 `memory_write`
- **THEN** 调用被权限矩阵拒绝，类型化错误回树

### Requirement: 会话启动注入索引

会话启动时系统 SHALL 把项目级 MEMORY.md 内容（存在时）注入首条 system 消息
（与项目指令、技能索引同一拼装位）；注入是一次性首条快照，会话中记忆变更
SHALL NOT 自动回灌当前会话。用户级记忆 SHALL NOT 全量注入。

#### Scenario: 有记忆时注入索引

- **WHEN** 项目记忆目录存在非空 MEMORY.md 且会话启动
- **THEN** 首条 system 消息包含索引内容；后续写记忆不改变本会话已注入文本

#### Scenario: 会话中写记忆不回灌

- **WHEN** 会话进行中模型调用 `memory_write` 成功
- **THEN** 磁盘内容更新，但本会话首条 system 消息保持原样
