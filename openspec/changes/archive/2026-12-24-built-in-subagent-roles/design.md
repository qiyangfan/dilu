# Design

## Context

See `proposal.md` for motivation and `specs/subagent-delegate/spec.md` for observable behavior.

当前 `DelegateTool` 接收一个独立任务 prompt、可选权限档位和后台标志；`SubagentRunner` 复用现有 `AgentLoop`，使用内存 journal，完成后仅返回摘要。角色提示词目前没有独立资源目录，子代理也没有 profile 级工具面。

本变更沿用 ADR-0016 的 native 插件和 L1 数据文件边界，以及 ADR-0018 的委派深度、权限继承、预算和后台任务语义。

## Goals / Non-Goals

**Goals:**

- 让父代理能明确选择 `research`、`review`、`implement` 三种内置子代理类型。
- 让每种角色的工具范围和后台策略可被运行时执行验证。
- 将简短英文提示词作为数据资源提供，并支持显式覆盖。
- 保持现有无 profile 委托的行为和会话格式兼容。

**Non-Goals:**

- 不新增可由提示词定义权限的自定义角色。
- 不改变现有子代理 journal、委托深度和工具预算模型。
- 不把产品/项目管理方法的完整阶段流程塞入子代理提示词。

## Decisions

### D1：用统一 profile 元数据表达角色差异

每个内置 profile 由同一组元数据描述：稳定 id、提示词资源、允许工具集合和是否允许后台执行。一次委托先解析 profile，再用同一份元数据过滤模型可见工具并拦截实际工具调用；有效工具面是 profile 允许集合与父会话授权的交集。

这比在提示词里写“不要写文件”可靠，也避免每个角色单独实现一套 agent loop。profile 元数据只在代码中登记；外部提示词文件不能改工具集合或父会话授权。

### D2：内置三个窄角色

- `research`：可读取工作区、使用符号查询，并在父会话授权允许且服务已配置时使用 `web_search`；不可写文件、运行命令、管理插件或再次委托；允许后台运行。
- `review`：可读取工作区和使用符号查询；不可写文件、运行命令、联网或再次委托；前台运行，使审查针对委托时的工作区状态。
- `implement`：可使用父会话授权允许的现有工具；有效权限沿用既有只减不增规则；只允许前台运行，避免子代理修改工作区时父代理继续并行写入。

`review` 的任务 prompt 必须给出可定位的审查范围；缺少范围时由角色提示词要求补充，而不是让 agent 自行扩大目标。`research` 和 `review` 作为只读角色，工具定义和工具执行两处都受 profile 限制。

### D3：提示词与权限元数据分开

默认提示词放在 `crates/dilu/prompts/subagents/{research,review,implement}.md`，作为仓库数据资源随二进制打包。`DILU_AGENT_PROMPTS_DIR` 可指向覆盖目录，文件名为 `<profile>.md`；每次启动子代理时读取匹配文件，文件不存在时使用内置默认值，存在但为空、无法读取或不是 UTF-8 时拒绝本次委托。

覆盖文件只替换角色指令文本。权限上限、允许工具、后台策略和委托深度始终来自 profile 元数据及父授权。角色指令作为 child system instruction 注入，任务 prompt 仍作为独立任务输入。

默认英文提示词草案：

```text
research.md
Investigate the assigned question using available sources. Separate verified facts from inference and cite source locations. Do not edit files. Return concise findings and unresolved questions.

review.md
Inspect only the assigned changes. Report confirmed defects with location, impact, and a concrete correction. If none are verified, say so. Do not modify files.

implement.md
Read and follow repository instructions. Complete only the assigned task, preserve unrelated edits, and verify your changes. Report changed paths and checks actually run.
```

提示词给出目标和硬边界，不预写完整审查清单或方法论步骤；实现和审查的实际工作由模型结合任务与仓库指令完成。

### D4：通过可选 profile 字段保持调用兼容

扩展现有 `delegate` 输入增加可选 `profile`。缺省时走当前通用路径，不额外注入角色提示词，也不改变当前可用工具。显式 profile 的结果附带 profile id；原有结果字段保留。未知 profile 在创建 AgentLoop 前报类型化输入错误。

不增加独立的 runner 类或第二套循环。Profile 策略与提示词只在既有 `DelegateTool` / `SubagentRunner` 路径上组合。

### D5：参考成熟流程，但把运行时角色与工作流阶段分开

Superpowers 的实现后独立审查适合映射为 `implement` 与 `review` 的职责分离；BMAD 的专职角色说明角色提示能减少重复交代，但其角色数量和流程重量不适合直接搬入。OpenSpec 和 Spec Kit 的主要价值是结构化产物与阶段门禁，由仓库现有 OpenSpec 流程承载，不为每个阶段再建立一个常驻 agent 类型。

参考资料：

- Superpowers：<https://github.com/obra/superpowers/blob/main/skills/subagent-driven-development/SKILL.md>
- OpenSpec：<https://openspec.dev/docs/schemas/spec-driven>
- Spec Kit：<https://github.github.com/spec-kit/>
- BMAD：<https://docs.bmad-method.org/reference/skills-and-agents/>
- oh-my-openagent：<https://github.com/code-yeongyu/oh-my-openagent/blob/dev/docs/guide/orchestration.md>

### D6：按任务预算熔断，不按工具次数截断

当前主代理每次 `AgentLoop.respond` 有 16 次工具调用上限，子代理单次委托有 8 次；这两个计数是每次响应内的硬截断，不是整段会话累计预算。它们不能代表长任务的 token 或轮次消耗，也会在任务尚有资源预算时提前停止。

主代理与子代理使用同一套任务预算策略：每个自主任务以 token 和模型轮次预算熔断；工具调用次数可记录和观测，但不作为独立硬停止条件。子代理默认使用父任务剩余预算，父代理可在委托时只分配更小的子预算；子代理消耗计入同一任务预算，不能因委托重新获得一份独立总预算。角色 profile 不额外降低预算。

预算耗尽时停止后续模型或工具执行，并把已完成工作与预算耗尽原因返回父会话。该策略保留宪法 Article 6 的熔断要求，同时允许任务在预算允许时执行远多于旧的 8 或 16 次工具调用。

### D7：参考产品以循环终止条件或可选预算控制长任务

对比官方文档与实现后，不把固定工具调用次数作为默认运行边界：

- OpenCode 的 agent `steps` 是可选迭代限制；未设置时继续运行，直到模型结束或用户中断，达到上限后要求模型总结（[agents 文档](https://github.com/anomalyco/opencode/blob/dev/services/site/src/docs/v1/content/agents.mdx)）。
- Pi 的 agent loop 在没有待处理工具结果或队列消息时结束，文档未给出默认工具调用或轮次数上限（[Pi agent package](https://github.com/badlogic/pi-mono/tree/main/packages/agent)）。
- Kimi Code 的 `max_steps_per_turn` 可配置；未设置或设为 0 表示不限步数（[配置文档](https://www.kimi.com/code/docs/en/kimi-code-cli/configuration/config-files.html)）。
- MiMo Code 说明逻辑循环没有固定最大周期数；文中另有上下文窗口与检查点机制（[长程任务说明](https://mimo.xiaomi.com/blog/mimo-code-long-horizon)）。
- Codex 的公开 agent-loop 说明没有给出工具调用总数上限（[agent loop 说明](https://openai.com/index/unrolling-the-codex-agent-loop/)）。
- ZCode 子代理提供可选 `maxTurns`，官方文档未给默认值；当前公开实现的 fallback 为 4（[文档](https://zcode.z.ai/en/docs/subagents)、[实现](https://github.com/zai-org/ZCode/blob/main/apps/zcode-cli/packages/core/src/runtime/methods/subagent.ts)）。MiniMax Code 提供 `maxSteps` 参数，但官方 SDK 文档未说明默认值（[SDK 文档](https://github.com/MiniMax-AI/minimax-code/blob/main/packages/code-sdk/README.md)）。

这些限制名分别是 `steps`、`turns`、`cycles` 或 agent loop 终止条件，并不都等于工具调用次数。Dilu 采用任务 token/轮次预算作为熔断依据，工具调用数只用于统计，不设置父代理或子代理固定上限。

### D8：子代理上下文、预算、深度和权限的产品对比

| Harness | 子代理上下文与返回 | 调用与嵌套 | 权限边界 |
|---|---|---|---|
| Dilu（本 change） | 独立内存 journal，父会话只接收最终摘要 | 不设固定工具调用数；委托深度最多 2 层 | 子代理继承父会话权限上限，显式请求只能收紧 |
| OpenCode | 新建 child session，使用新上下文并返回 session id / 阶段报告 | `steps` 可选；未配置时没有固定 step 上限；嵌套最多 1 层 | 子代理按自己的配置授权；父代理的 `subagent` 规则控制可启动对象 |
| Pi（核心）/ pi-subagents（扩展） | Pi 核心没有内置 subagent；该扩展使用独立 session，嵌套 child 默认仅内存，transcript 可写文件 | 扩展默认 turn 不限，嵌套深度默认 2 | 子代理使用自己的 tools/extensions 设置；父限制不会自动继承，需显式配置 |
| ZCode（z.ai） | 子代理上下文隔离，完成结果摘要回父会话 | 支持 `maxTurns`；公开实现的 fallback 为 4；子代理不能再派生子代理 | 默认继承主会话可用工具，可用 allowlist 收紧 |
| Kimi Code | 独立 context，父代理只收最终结果；子代理实例可以用自身历史恢复 | 文档没有子代理调用次数上限；内置角色默认不再委派，自定义 allowlist 可开放更深嵌套 | 继承主代理权限规则与已接受的 always-allow 授权，并受 agent allowlist 约束 |
| MiniMax Code | 有子代理 Agent；TUI 文档未说明 journal 具体存储方式 | 暴露 `maxSteps` 参数，但未公开默认值；深度和子代理单独调用上限未说明 | 工具授权与审批按主程序直接工具调用规则处理；更细的继承行为未说明 |
| MiMo Code | workflow 可启动子 agent；公开文档没有说明 child journal 的保存细节 | 有并发限制及深度/循环保护，但公开材料未说明统一的默认深度 | 通过 `permission.task` 的 allow/deny/ask 规则约束可启动对象 |
| Codex | 每个子代理使用独立 thread，父代理接收结果 | `agents.max_depth` 默认 1；没有公开的子代理工具调用次数上限 | 继承父代理 sandbox 和 approval 设置；另有子代理并发线程上限 |

来源：

- OpenCode：[subagent 工具](https://opencode.ai/docs/tools)、[agents](https://opencode.ai/docs/agents)
- Pi：[agent package](https://github.com/badlogic/pi-mono/tree/main/packages/agent)；扩展 [pi-subagents](https://github.com/tintinweb/pi-subagents)
- ZCode：[subagents](https://zcode.z.ai/en/docs/subagents)、[实现](https://github.com/zai-org/ZCode/blob/main/apps/zcode-cli/packages/core/src/runtime/methods/subagent.ts)
- Kimi Code：[agents and sub-agents](https://www.kimi.com/code/docs/en/kimi-code-cli/customization/agents.html)
- MiniMax Code：[TUI capabilities](https://github.com/minimax-ai/minimax-code/blob/main/docs/tui-capabilities.md)、[SDK](https://github.com/MiniMax-AI/minimax-code/blob/main/packages/code-sdk/README.md)
- MiMo Code：[workflow 工具](https://github.com/XiaomiMiMo/MiMo-Code/blob/main/packages/opencode/src/tool/workflow.txt)
- Codex：[subagents](https://learn.chatgpt.com/docs/agent-configuration/subagents?site_locale=en&surface=app)、[配置 schema](https://github.com/openai/codex/blob/main/codex-rs/core/config.schema.json)

这些差异说明独立上下文、摘要回传、权限继承与深度策略是可分别选择的设计点。Dilu 保留权限只减不增和明确的两层深度边界；移除 8 次工具调用硬上限，父子运行统一按任务预算熔断。

### D9：子代理从父代理有效执行策略派生，角色只能收紧

当前 `SubagentRunner` 手工构造子 `AgentLoop`，只传了权限档位、sandbox、symbol enhancer 和 event bus；没有传父代理的 approval interceptor/gateway、context token threshold、background task table 等状态。父代理配置审批时，子代理因审批缝未接入而可能只按权限档位执行，无法保证继承父代理的完整审批策略；父代理启用上下文压缩时，子代理也没有相同阈值。

定案为同一份只读 `AgentExecutionPolicy` 供父子代理使用。它包含父代理当前有效的工具面、授权档位、approval gate/gateway、sandbox、审计、后台工具上下文、上下文预算与压缩阈值。子代理从该策略构造运行时；profile 只通过 allowlist 和行为策略收紧，不得增加能力。子代理不复制父会话消息历史，只接收任务输入、项目指令及完成任务所需的显式上下文。

这比继续逐个转发 `.with_*` builder 字段多一个共享结构，但可避免新增安全控制时父子接线漂移。运行时仅共享只读配置与现有 `Arc`/网关句柄，不复制大型状态；无需会话格式迁移。

### D10：保留子代理独立内存 journal，并复用上下文覆盖层

独立 journal 可将子代理的工具轨迹与父会话隔离，父会话仍只收到委托和最终摘要。journal 继续是子代理生命周期内的内存数据，不落入父会话历史。

当前 `MemoryJournal::append_summary_overlay` 是空操作，且子代理没有继承父代理的 `context_token_limit`；因此移除工具次数硬上限后，子代理模型视图可能随消息增长而超过上下文窗口。让 `MemoryJournal` 在内存中保存 `SummaryOverlay`，并从 `AgentExecutionPolicy` 继承同一上下文阈值；摘要失败时按现有压缩规范回退到原始视图。压缩只改变模型视图，不删除子代理内存 journal 中的原始消息。

## Risks / Trade-offs

- **角色工具面与实际执行过滤不一致** → 用同一 profile 元数据驱动模型可见定义和调用前检查，并为每个被禁止工具写拒绝测试。
- **研究角色查询可能触发网络访问** → `web_search` 仍经过父会话授权、既有出口规则和审计；profile 本身不授予网络权限。
- **提示词覆盖内容误导模型** → 覆盖只改指令文本，安全边界始终由工具面、父授权与深度/预算限制执行。
- **英文简短提示词在不同模型上的表达效果有差异** → 以角色可观察行为验收，不绑定某家模型的措辞习惯；后续跨协议验收沿用现有 provider 测试矩阵。
- **同步实现会增加前台等待时间** → `implement` 必须前台运行以避免父子同时写工作区；其他现有通用委托调用的行为不变。

## Migration Plan

这是向后兼容的可选字段扩展。旧会话和无 `profile` 的旧调用继续按通用委托处理；不迁移会话记录。回退时撤销 profile 解析和默认提示词资源即可，旧委托路径仍可独立工作。

## Acceptance Comparison

| 项目 | 当前通用委托 | Profile 方案 |
|---|---|---|
| 复杂度 | 单一 prompt 和父权限，执行简单 | 增加一份 profile 元数据和提示词解析；仍复用现有 runner |
| 性能 | 无 profile 解析开销 | 读取小型提示词文件；无额外模型调用 |
| 兼容性 | 现有输入和结果 | 新字段可选，旧会话格式不变 |
| 测试 | 委托、深度、权限、预算、后台事件 | 额外验证角色可见工具、执行拒绝、提示词来源和后台规则 |
| 维护 | 每次委托重复说明角色边界 | 新角色沿同一元数据路径加入，权限仍集中审计 |
