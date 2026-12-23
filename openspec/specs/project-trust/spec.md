# project-trust Specification

## Purpose

项目信任闸：项目内 hooks / 配置 / 技能等可执行内容以首次加载的哈希为信任
基线（`.dilu/trust.json`），内容变更即拒载（fail closed），需显式重信任。
防止项目内被植入或篡改的可执行配置在用户无感知时生效。

## Requirements

### Requirement: 首用即建基线

系统 SHALL 在会话启动时检查 `<workspace>/.dilu/trust.json`；不存在时 SHALL 建立
基线记录，包含 workspace 规范路径、实际注入的项目指令文本（AGENTS.md 逐目录
发现结果及启用的兼容指令）SHA-256、技能索引文本的 SHA-256；两者缺失时对应
字段 SHALL 记为 `null`。摘要必须与随后送入会话的文本一致。

#### Scenario: 首次启动建立基线
- **WHEN** workspace 无 `.dilu/trust.json` 且存在 AGENTS.md 与技能
- **THEN** 系统写入含两者摘要的信任记录，会话正常启动

#### Scenario: 空项目基线
- **WHEN** workspace 无 AGENTS.md 也无技能
- **THEN** 信任记录对应字段为 `null`，会话正常启动

### Requirement: 变更即拒绝（fail closed）

信任记录存在时，系统 SHALL 重算当前 AGENTS.md 与技能索引摘要并逐项比对；
任何不一致或信任记录损坏 SHALL 使会话拒绝启动，错误信息 SHALL 指明变更项
并给出重信任方式（删除 `.dilu/trust.json`）。

#### Scenario: 项目指令被篡改
- **WHEN** AGENTS.md 内容与基线摘要不符
- **THEN** 会话拒绝启动，错误信息含 `AGENTS.md` 与重信任指引

#### Scenario: 新增技能
- **WHEN** 基线时无技能、启动时 `.agents/skills` 出现有效技能
- **THEN** 会话拒绝启动，错误信息含 `skills` 与重信任指引

#### Scenario: 兼容项目指令被篡改
- **WHEN** 已启用的兼容指令文件（如 `.claude/CLAUDE.md`）与基线摘要不符
- **THEN** 会话拒绝启动，错误信息含 `project instructions` 与重信任指引

#### Scenario: 信任路径为符号链接
- **WHEN** `.dilu` 或 `.dilu/trust.json` 是符号链接
- **THEN** 系统拒绝读取、跟随或写入目标，且会话拒绝启动

#### Scenario: 信任记录损坏
- **WHEN** `.dilu/trust.json` 不是合法 JSON 或版本未知
- **THEN** 会话拒绝启动（fail closed），错误信息含 `trust`

### Requirement: 重信任为显式动作

重信任 SHALL 只能通过删除信任记录文件完成；系统 SHALL NOT 提供任何静默
重置路径（环境变量、配置项均不得绕过比对）。

#### Scenario: 删除后重信任
- **WHEN** 用户删除 `.dilu/trust.json` 后再次启动会话
- **THEN** 系统以当前内容重建基线，会话正常启动
