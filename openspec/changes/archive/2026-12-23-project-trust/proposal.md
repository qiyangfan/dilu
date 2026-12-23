# 提案：项目信任闸（hooks/配置/技能哈希信任统一）

## 为什么

会话首条 system 注入两份项目侧文本：逐目录发现的 AGENTS.md 项目指令（及启用的兼容
指令，如 `.claude/CLAUDE.md`）与技能索引（`.agents/skills`）。两者都是仓库内容，
攻击者在 PR 里改一行就能向模型注入指令（ROADMAP M2「hooks / 配置 / 技能哈希信任 + 项目信任闸」）。
hooks 配置已有 SHA-256 信任闸（M1 交付），本 change 把同一机制扩到项目指令与
技能索引，并提供统一的项目信任闸语义。

## 变更内容

1. `dilu-core` 新增 `trust.rs`：`TrustRecord`（版本化 JSON，落 `<workspace>/.dilu/trust.json`），
   记录 workspace 规范路径、AGENTS.md 摘要、技能索引摘要。
2. 会话启动校验（RuntimeBackend::new）：已有信任记录 → 逐项比对摘要，
   不符 → 会话拒绝启动（fail closed），错误信息指明哪个文件变了、如何重信任；
   无信任记录 → 建立基线（首用即信任，与 hooks 首载同口径）。
3. 重信任动作 = 用户显式删除 `.dilu/trust.json`（与 hooks `allow_change` 口径一致；
   不做交互式确认 UI，M3 候选）。
4. AGENTS.md 与技能都不存在的 workspace：摘要记 `null`；后续出现任一文件视为变更，
   同样 fail closed。

## Non-goals

- 不做逐 hook/逐技能细粒度信任（沿用 hooks 现有整档摘要口径）。
- 不做信任提示交互 UI / GUI 弹窗（M2 保持可脚本化；文本错误信息承载指引）。
- 不覆盖 MEMORY.md（模型自管理上下文，写路径有审批；与仓库注入面不同类）。

## 验收口径

- 首次启动建基线；二次启动哈希一致 → 正常。
- 改 AGENTS.md 后启动 → 拒绝，错误含 `AGENTS.md` 字样。
- 新增技能文件后启动 → 拒绝，错误含 `skills` 字样。
- 删除 `.dilu/trust.json` → 重新建立基线，正常启动。
- trust 文件损坏（非法 JSON）→ fail closed 拒绝启动。
