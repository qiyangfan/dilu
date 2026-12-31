# skills-compat Specification

## Purpose

定义技能开放标准兼容（`.agents/skills/<name>/SKILL.md`）的只读发现面：扫描 workspace
单层技能目录，解析 frontmatter `name`/`description`（含闭合围栏校验），生成每技能
一行索引并入会话首条 system 消息；正文按需由模型经只读工具自取，损坏条目跳过并
注记，扫描失败降级为空索引不阻断启动。

## Requirements

### Requirement: 技能索引不设内容哈希审批

系统 SHALL 把技能索引作为模型上下文直接加载，SHALL NOT 对技能目录或索引文本做哈希信任基线或改动拦截；新增、删除或更新技能 SHALL NOT 阻断会话启动。

#### Scenario: 新增或更新技能后正常启动

- **WHEN** 已有会话之后 `.agents/skills` 新增或修改了有效技能
- **THEN** 新会话正常启动并加载更新后的技能索引，不要求删除任何信任记录文件

### Requirement: 技能索引扫描遵循开放标准布局

系统 SHALL 扫描工作区下 `.agents/skills/*/SKILL.md`（单层），SHALL 从每个 SKILL.md 的
YAML frontmatter 提取 `name` 与 `description`，SHALL 生成每技能一行的索引文本；
`name` 缺失或 frontmatter 解析失败的条目 SHALL 被跳过并在索引尾部以一行注记说明数量。

#### Scenario: 两个合法技能生成两行索引

- **WHEN** `.agents/skills/a/SKILL.md` 与 `.agents/skills/b/SKILL.md` 均含合法
  name/description frontmatter
- **THEN** 索引包含两行，每行含技能名、description 与 SKILL.md 的相对路径

#### Scenario: 无 skills 目录返回空索引

- **WHEN** 工作区不存在 `.agents/skills/` 目录
- **THEN** 技能索引为空字符串，不产生额外段落

#### Scenario: 损坏条目跳过并注记

- **WHEN** 某技能目录的 SKILL.md 缺 name 或 frontmatter 非法
- **THEN** 该条目不进索引，索引尾部出现一行「跳过 N 个无效技能」类注记

### Requirement: 技能索引入会话且只读

系统 SHALL 把技能索引并入会话首条 system 消息（与项目指令同段组装），SHALL NOT 提供
任何写路径；技能正文 SHALL NOT 预载进上下文，由模型经既有只读工具按索引中的路径获取。

#### Scenario: 索引随首条 system 消息持久化

- **WHEN** 新会话开始且工作区存在合法技能
- **THEN** 首条 system 消息含技能索引段，并经会话存储 append-only 持久化

#### Scenario: 读取失败静默降级

- **WHEN** 扫描过程发生 IO 错误
- **THEN** 技能索引按空处理，不阻断会话启动
  （实现口径：由 runtime 侧 `.ok()` 兜底保证；core 层保留 Err 传播）

### Requirement: TUI SHALL install validated local skills into the workspace

The system SHALL accept a local skill directory or its `SKILL.md`, validate the existing skills format, and copy it under `.agents/skills/` without replacing an existing skill. Installation SHALL reject symlinks, paths escaping the selected source or workspace, invalid frontmatter, excessive depth, file count, or total size. It SHALL NOT execute installation-time files. Management approval SHALL be granted before any destination file is created.

#### Scenario: Install a valid local skill

- **GIVEN** management approval is granted and the destination name is unused
- **WHEN** the user installs a valid local skill directory
- **THEN** the skill is copied into the workspace and appears in the refreshed skill index

#### Scenario: Reject an existing destination

- **GIVEN** a skill with the destination name is already installed
- **WHEN** the user attempts to install another skill with that name
- **THEN** the existing files remain unchanged and the install reports a conflict

#### Scenario: Reject unsafe skill content

- **GIVEN** the source contains a symlink, invalid frontmatter, path traversal, or exceeds a safety limit
- **WHEN** the user attempts installation
- **THEN** no skill files are installed

#### Scenario: Deny install before writing

- **GIVEN** management approval is denied
- **WHEN** the user attempts installation
- **THEN** the destination is unchanged

### Requirement: TUI SHALL invoke a skill for one model request

The TUI SHALL load the named skill body for `/skill <name> [request]` and apply it as an ephemeral system instruction for that model request. The skill body SHALL NOT be appended to the session journal. The user's request SHALL remain the user message, and any tool call SHALL continue through normal permission and approval checks.

#### Scenario: Invoke an installed skill

- **GIVEN** the named skill is installed and valid
- **WHEN** the user invokes it with a request
- **THEN** the current model request receives the skill instructions and the request text

#### Scenario: Keep skill instructions out of session history

- **GIVEN** a skill is invoked
- **WHEN** the model request is assembled
- **THEN** the skill body is present only in the ephemeral request view and not in persisted journal messages

#### Scenario: Reject an unknown skill

- **GIVEN** no installed skill has the requested name
- **WHEN** the user invokes it
- **THEN** no model turn is sent and the TUI reports that the skill is unavailable
