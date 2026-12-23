# skills-compat Delta Spec

## ADDED Requirements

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
