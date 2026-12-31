# project-instructions Specification

## Purpose

定义项目指令（AGENTS.md 逐目录发现）进入模型上下文的行为契约：新会话首个 system
消息快照一次「仓库根 → 工作目录」逐级 AGENTS.md（根优先、越深越后），单文件 64 KiB
截断，`.claude/CLAUDE.md` 仅在配置 `compat_claude: true` 时逐级回退且永不写、永不读
用户级目录、拒读符号链接。对应 ADR-0003。

## Requirements

### Requirement: 项目指令作为上下文加载，不设内容哈希审批

系统 SHALL 把 AGENTS.md 及启用的兼容项目指令作为普通上下文加载，SHALL NOT 对其内容做哈希信任基线或改动拦截；指令文件新增、修改或删除后，下一次新会话 SHALL 正常加载当前内容并启动。

#### Scenario: 修改项目指令后正常启动

- **WHEN** 已有会话之后 AGENTS.md 内容被修改
- **THEN** 新会话正常启动并加载修改后的指令，不要求删除任何信任记录文件

### Requirement: 逐目录发现 AGENTS.md 并注入系统提示

系统 SHALL 在每次新会话首个 system 消息组装时，从工作区根向上定位仓库边界（存在 `.git`
的最近祖先目录；无 `.git` 时以工作区根为边界），然后收集「仓库根 → 当前会话工作目录」
路径链上每级的 `AGENTS.md`，按根优先顺序拼接进系统提示；拼接顺序 SHALL 为仓库根在最前、
越深越后。文件不存在时系统 SHALL 正常工作（无指令即无附加文本）。

#### Scenario: 根与子目录指令按序拼接

- **WHEN** 仓库根与 `crates/app/` 各有一份 AGENTS.md，会话工作目录为 `crates/app/`
- **THEN** 系统提示包含根文件内容在前、`crates/app/AGENTS.md` 内容在后

#### Scenario: 无 AGENTS.md 时系统提示不受影响

- **WHEN** 仓库内没有任何 AGENTS.md
- **THEN** 系统提示只含内置基线文本，不出现空段落

#### Scenario: 工作区不在 git 仓库内

- **WHEN** 工作区根向上没有 `.git` 祖先
- **THEN** 以工作区根为仓库边界，只发现根及其子路径链上的 AGENTS.md

### Requirement: `.claude` 兼容只读且默认关闭

系统 SHALL 支持读取 `.claude/CLAUDE.md` 作为 AGENTS.md 缺失时的兼容回退（每目录级独立
回退），但 SHALL 默认关闭、仅在配置 `compat_claude: true` 时开启；兼容面 SHALL 只读——
系统 SHALL NOT 写入、删除或修改 `.claude` 下任何文件；系统 SHALL NOT 读取任何用户级
兼容目录（`~/.claude`、`~/.codex` 等）。

#### Scenario: opt-in 开启后回退读取 CLAUDE.md

- **WHEN** 配置 `compat_claude: true` 且某目录只有 `.claude/CLAUDE.md` 没有 AGENTS.md
- **THEN** 该目录级使用 `.claude/CLAUDE.md` 内容

#### Scenario: 默认关闭时不读 .claude

- **WHEN** 配置 `compat_claude` 为 false 或未设置且目录只有 `.claude/CLAUDE.md`
- **THEN** 该目录级无指令文本

#### Scenario: 兼容读取绝不写入

- **WHEN** opt-in 开启且 `.claude/CLAUDE.md` 被成功读取
- **THEN** 该目录树内不发生任何写操作（文件内容与 mtime 不变）

### Requirement: 单文件大小有界

单份指令文件超过 64 KiB 时系统 SHALL 截断到 64 KiB 并在末尾追加一行截断标记，SHALL NOT
因超大文件撑爆上下文或报错中断会话。

#### Scenario: 超大指令文件被截断

- **WHEN** 某级 AGENTS.md 大于 64 KiB
- **THEN** 系统提示只含其前 64 KiB 内容与截断标记行，会话正常继续
