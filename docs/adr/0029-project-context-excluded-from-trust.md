# ADR-0029：项目指令与技能不进入内容哈希信任闸

- 状态：已接受（2026-12-30）
- 依据：宪法 Article 1（配置驱动、安全优先的边界）、Article 2（安全面 fail closed 只用于真实执行面）；ADR-0016（审批引擎锚定可执行动作）

## 决策

**删除项目指令与技能的内容哈希信任闸（`.dilu/trust.json`）。** `AGENTS.md`、启用的兼容项目指令（如 `.claude/CLAUDE.md`）和 `.agents/skills` 作为模型上下文直接加载，修改、新增或删除后下次会话自然生效，不阻断启动、不要求手工删除信任文件。可执行配置继续走各自的门槛：`.dilu/hooks.json` 保留 `.dilu/hooks.lock` 哈希信任闸，工具动作由权限、审批与沙箱约束。

## 理由

- 调研的同类工具（pi、opencode、Codex CLI、Claude Code、MiniMax Code、Step Code、MiMo Code、ZCode、Kimi Code）中，没有任何一家对 `AGENTS.md` 或技能文件做内容哈希并在改动时拒绝启动；门槛要么按项目目录记忆信任（pi / Claude Code / Step Code），要么只针对可执行 hooks 做内容哈希审查（Codex / ZCode），要么项目级根本没有 hook 文件（Kimi Code）。
- 首次启动静默建立基线并不能判断首次内容是否恶意，只能检测后续变更；对提示文本而言，收益低于正常 `git pull`、技能更新和指令编辑被反复阻断的成本。
- 提示注入不能靠内容哈希根治，真正可执行的动作已经由权限档位、审批引擎和沙箱兜底。把上下文内容当作执行配置来审批，属于放错层的校验。

## 被否决的备选

- **保留 AGENTS.md 哈希，只排除技能**：仍会对正常的项目指令更新拒绝启动，和同类工具不一致；否决。
- **改为目录级信任弹窗（pi / Claude Code 风格）**：对当前只有指令与技能这两类上下文资源的 dilu 来说，多一层首次确认没有对应到具体可执行动作，反而增加审批噪音；等未来接入项目级可执行扩展时再按扩展类型设计；否决。
- **完全删除 hooks 哈希信任闸**：hooks 会执行本地进程，属于真实执行面，保留其独立信任闸；否决。

## 翻转触发条件

- 若未来项目指令或技能标准引入自动执行脚本、安装钩子或可自动运行入口，它们不再只是上下文文本，应纳入可执行配置的信任机制。
- 若接入项目级可执行扩展（插件、MCP 配置等），需要单独设计目录级或声明级信任，不沿用本 ADR 的上下文豁免。

## 后果

- 删除 `crates/dilu-core/src/trust.rs`、`RuntimeError::Trust` 和 `openspec/specs/project-trust`。
- 旧版 `.dilu/trust.json` 不再被读取或校验，可安全忽略或删除。
- 项目指令与技能的行为契约分别落在 `project-instructions` 与 `skills-compat` 规格；hooks 信任仍由 `lifecycle-hooks` 规格约束。
