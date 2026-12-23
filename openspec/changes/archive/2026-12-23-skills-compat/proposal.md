# Proposal: skills-compat

## Why

ROADMAP M1「技能开放标准兼容」。行业已形成 `.agents/skills/<name>/SKILL.md` 事实标准
（frontmatter `name`/`description`，正文指令，可选 `allowed-tools`）。dilu 的 TUI 没有
技能发现与加载面，模型拿不到技能清单；本 change 让 dilu 读这一标准布局，把技能注入
会话上下文，模型即可按需读取技能正文。

## What Changes

- 新增 `dilu-core/src/skills.rs`：扫描 `<workspace>/.agents/skills/*/SKILL.md`，
  解析 frontmatter（`name`、`description`），生成「技能索引」文本（名字 + 一句话
  说明 + 正文相对路径）。
- AgentLoop system 组装追加「可用技能」段：索引常驻上下文（每条一行，便宜）；
  正文不预载，模型用既有 `read_file` 工具按路径读取。
- 安全边界：只扫 workspace 单层目录；frontmatter 解析失败或 name 缺失的条目跳过
  并在索引尾注记；索引行描述截断 160 字符（正文不预载，模型经 read_file 按需自取，
  大小由模型自控）。
- 只读：扫描只读文件，无写路径；非 `.agents/skills` 布局零影响（返回空索引）。

## Impact

- Affected specs: skills-compat（新能力域）
- affected code: dilu-core（新模块 + agent.rs system 组装一处）、dilu（runtime 快照一次）
- 不改 TUI、不改工具面、不改 provider。
