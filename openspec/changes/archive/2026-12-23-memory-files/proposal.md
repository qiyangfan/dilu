# memory-files 提案：长期记忆最小形态（MEMORY.md 索引 + 主题文件）

## Why

M1 ROADMAP 条目「长期记忆最小形态」（ADR-0008 二修提前）：跨会话持久记忆用扁平文件
分治——MEMORY.md 索引（限行数）+ 主题文件（正文）。模型经专用记忆工具自编辑
（Anthropic memory tool 执行器模式：服务端给原语、harness 实现执行器），
会话启动把索引注入 system 上下文。不上向量库/知识图（ADR-0008 已否决）。

## What Changes

- 新增 `dilu-core/src/memory.rs`：记忆目录布局与守护逻辑。
  - 项目级（默认）：`<workspace>/.dilu/memory/MEMORY.md` + `topics/*.md`；
  - 用户级（`~/.dilu/memory/`，显式 opt-in）：本 change 只做目录解析与注入豁免
    （**永不全量注入**，仅索引行数守护），检索命中进入留给后续 change；
  - 索引守护：MEMORY.md 超过行数上限（默认 200 行）时写入拒绝，返回确定性错误
    （防记忆膨胀，ADR-0008 决策 1）。
- 新增三个原生工具（注册进 `PluginRegistry`，走既有权限矩阵）：
  - `memory_read`（读类）：读 MEMORY.md 或指定主题文件；
  - `memory_write`（写类）：写主题文件；覆盖写前自动留可回退副本
    （`topics/*.md.bak`，宪法 Article 4 记忆数据纪律：整理前必须有可回退副本）；
  - `memory_index`（写类）：重写 MEMORY.md 索引（唯一允许写索引的入口，行数守护在此）。
- 会话启动注入：`RuntimeBackend` 构建时读 MEMORY.md（存在才注入，缺失静默跳过），
  以独立 system 附件段落并入首条 system 消息（与项目指令、技能索引同一拼装位），
  append-only 首条快照语义不变。
- 权限映射：`memory_read` → 读类；`memory_write` / `memory_index` → 写类
  （WorkspaceWrite 及以上可用，只读档拒绝）。
- 非目标（Non-goals）：不做语义检索/嵌入（检索 = 模型自己 grep/read）；
  不做用户级记忆的跨项目流动；不做 distill 自动沉淀（M2 后独立小阶段，
  proposal-only 已在 ADR-0008 冻结）；不做记忆合并整理工具链。

## Impact

- Affected specs: memory-files（新能力域）
- Affected code: dilu-core（memory.rs 新模块 + tools 注册）、dilu（runtime 注入接线）
- 测试先行域：会话存储（注入不破坏 append-only 首条快照）；
  权限判定（只读档拒写）随既有矩阵，新增用例先红后绿。
