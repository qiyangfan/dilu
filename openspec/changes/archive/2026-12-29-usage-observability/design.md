# Design

## Context

See `proposal.md` for motivation and `specs/` for the observable contract.

目前 `TokenUsage` 在 provider 层归一化出 `input_tokens`、`output_tokens`、`cache_read_tokens` 与 `cache_creation_tokens`，其中 `input_tokens` 是包含缓存读写的总输入；Anthropic 适配器把原生 input（不含缓存）加总缓存读/写，OpenAI/Gemini/DeepSeek 的 prompt 本身已含缓存。现状缺口：Gemini 只取 `candidatesTokenCount`，没有把 `thoughtsTokenCount` 并入输出；OpenAI 兼容与 Responses 没有读取缓存写或 reasoning 明细；Anthropic 1 小时缓存写没有单独字段；`saturating_add` 遇到异常值会截断而不报错。Agent 已把 provider usage 计入任务预算，并用单调时钟记录完整 provider 请求耗时。`provider_completed` 事件目前只有 model、duration 和 output token。

各内置 provider 的 `metadata()` 当前都返回空 metadata，`ModelRegistry` 尚未接入运行时。`DILU_CONTEXT_TOKEN_LIMIT` 只控制本地压缩守护。压缩工具另有基于 UTF-8 字节上界的本地估算，但它是压缩提示用的近似值，不是 provider 用量。TUI backend 只回传回答文本，底栏没有用量状态；`dilu run --format jsonl` 已转发 lifecycle event，text 输出只写回答。

## Goals / Non-Goals

**Goals:**

- 在不改变会话 journal 格式的前提下，为每个有 provider usage 的请求形成一份逐字段可空的用量摘要。
- 用一份摘要驱动审计事件、JSONL 和 TUI，避免三处计算口径分叉。
- 固定跨 provider 的 token 口径和校验规则，保证子集不重复累加、总数可核对。
- 以精确匹配的厂商模型资料填充上下文窗口及其口径；资料不足时保留 unknown。
- 保持既有 JSONL version 1 兼容；TUI 汇总限定于当前进程。

**Non-Goals:**

- 缺少 usage 时本地估算请求输入/输出并伪装成用量；OpenCode 的上下文估算只服务其 `/context` 与压缩界面，不进入本能力。
- 计算或展示当前上下文占用；本变更只显示“请求输入占窗口上限比例”并标明口径，上下文估算另立变更。
- 提供 streaming、TTFT 或生成阶段 TPS；需要单独设计 provider 流式协议与中断语义。
- 新增持久化 usage store、跨进程历史报表、账号余额/订阅额度查询。
- 计算或展示费用估算。费用不是“token 乘一张单价表”就能准确得到，需要单独的定价档位模型与交互选择，见决策 8。

## Decisions

### 1. 只记录 provider 回报的 usage，缺失保持 unknown

保留 provider 回报的归一化 input/output/cache 数。观测记录对每个数值字段使用 `Option`，缺失即 unknown；provider 成功返回但 usage 对象缺少该协议必填的 input/output 时按协议错误处理，不生成成功用量摘要。未返回 usage 的成功请求仍可出现在逐请求明细并显示 unknown，但不计入 token 累计，也不补零或做本地估算。

为什么采用这个边界：pi 与 OpenCode 的用量统计全部来自 provider usage，OpenCode 的本地估算只进入单独的上下文估算组件；CC Switch 遇到全零/无 usage 的合成事件直接丢弃，不对请求 token 做估算。把本地估算混进用量会让累计、缓存比例和速率都失去可比性，也会让“估算值”看起来像厂商计量。`usage-observability` 因此把 provider 作为唯一 token 来源；压缩模块已有的本地估算不接入事件与 TUI 用量。

替代方案：保留原先设想的 input/output 本地 fallback，并混合来源展示。它需要额外的来源标签、混合来源汇总规则和估算精度说明，收益只覆盖不回 usage 的第三方兼容端点，代价是用户无法分清哪些数字是厂商计量。本变更选择明确显示未知；若未来确需上下文长度辅助信息，另立独立的上下文估算变更并明确不进入用量事件。

### 2. 统一 token 口径：总数含子集，子集不重复累加

归一化契约固定为：

- `input_tokens`：provider 回报的全部 prompt 输入，包含未缓存输入、缓存读取与缓存写入。
- `output_tokens`：provider 回报的全部计费输出，包含 thinking/reasoning。
- `cache_read_tokens`、`cache_write_tokens`、`cache_write_1h_tokens`、`reasoning_tokens`：可选子集，分别属于 input 或 output，**不能**再加进总数。
- 单次请求总 token 数 = `input_tokens + output_tokens`（两者均已知时）；任何一个缺失，总数为 unknown。provider 原生 `total_tokens` 字段不直接充当归一化总数：MiniMax SDK 的 `totalTokens` 就不含缓存，是否含缓存随厂商而异；统一总数只从归一化后的 input/output 推导，也不再把缓存或 reasoning 补加一次。
- 不变量：`cache_read_tokens + cache_write_tokens <= input_tokens`，`cache_write_1h_tokens <= cache_write_tokens`，`reasoning_tokens <= output_tokens`。不变量不成立时按协议错误处理，不静默截断成看似合理的数。
- 数值必须是非负整数且不超出实现可表示范围；负数、非整数或溢出按协议错误处理，不饱和截断。累计加法溢出同样不采用回绕或饱和值，而将累计标为未知或错误。

各内置适配器固定换算规则并用 fixture 测试锁住：

- **Anthropic**：原生 `input_tokens` 不含缓存，归一化 input = 原生 input + `cache_read_input_tokens` + `cache_creation_input_tokens`；缓存写总数为 `cache_creation_input_tokens`，1 小时写取 `cache_creation.ephemeral_1h_input_tokens`（存在时）；`output_tokens` 已含 thinking，存在 `output_tokens_details.thinking_tokens` 时记为 `reasoning_tokens` 子集。
- **OpenAI Chat / Responses / DeepSeek**：原生 prompt/input 已含缓存，保持为总输入；缓存读取从协议对应字段读取（`cached_tokens`、`prompt_cache_hit_tokens` 等），存在缓存写字段时读取，缺字段保持 unknown；输出已含 reasoning，存在 reasoning 明细时只作为子集。
- **Gemini**：`promptTokenCount` 已含缓存，作总输入；`candidatesTokenCount` 不含思考 token，归一化 output = `candidatesTokenCount + thoughtsTokenCount`，`thoughtsTokenCount` 记为 `reasoning_tokens` 子集；缓存读取取 `cachedContentTokenCount`。
- **缺失与零**：协议明确把缺省字段定义为 0 时适配器可写 `Some(0)`；协议没有该保证时缺失保持 unknown；字段存在且值为 0 时保留零，不仅因值为 0 就去猜其他字段。当前 DeepSeek `prompt_cache_hit_tokens=0` 被过滤成 `None` 的行为要修正为显式零。部分网关会把缓存写并入 input 却从不单列 `cache_write_tokens`：此时 input 与 total 仍已知，缓存写保持 unknown，不能当成 0，也不能从 input 中臆测扣除。
- **全缓存命中**：provider 可能回报未缓存输入为 0、缓存读取大于 0（如 Anthropic 原生 `input_tokens=0`、CC Switch 的 `input=0, cacheRead>0` 记录）。归一化 input 应包含缓存读，因此大于 0、缓存比例 100%，不能因原始 input 为 0 就丢弃该请求。

为什么采用“总数含子集 + 可选子集”：pi 内部用非重叠分项（input 不含缓存）加总，OpenCode 的 `Usage` 契约用含缓存的覆盖式总数并同时保存非重叠细分，CC Switch 则按应用类型把原生值换算成非重叠分项。三者最终都靠严格定义避免把缓存或 reasoning 加两次。本变更保留 dilu 现有的“总输入含缓存”对外语义，同时显式保存子集与不变量，使缓存比例、费用和 TUI 都能从一个契约推导。

替代方案：像 OpenCode 存储层那样只存非重叠分项（fresh input、cache read、cache write、visible output、reasoning），展示时再相加。它同样正确，但会改变现有 `TokenUsage.input_tokens/output_tokens` 的对外语义并扩散到预算和现有调用方；也更难直接表达 Anthropic 原生不含缓存、OpenAI 原生含缓存的差异。保留现有总数语义并补足明细与校验，改动面更小。

### 3. 缓存比例使用总输入作分母，累计只加 provider 回报值

缓存读取比例使用 `cache_read_tokens / input_tokens`；仅当 `cache_read_tokens` 与 `input_tokens` 都已知且 input 非零时计算，范围 0.0–1.0。这里的 input 已包含缓存读与缓存写，分母不能再加缓存读写，否则会重复计数；ZCode 的上下文统计与 OpenCode 的缓存统计都明确采用这一分母。写入数、1 小时写入数分别显示，不从读写关系推断其余缓存字段。缓存字段缺失保持未知，不根据 provider ID 或文本内容推断；显式零显示为 0。此口径与 OpenCode 统计命令和 CC Switch 手册一致（命中 / 全部输入），也与 pi footer 的 read 占完整 prompt 比例一致。

累计只汇总有 provider usage 的请求的已知字段：逐请求总 token 数 = input + output，子集不再添加；缓存读/写与 reasoning 在明细中按子集展示，不进入总量。没有任何 usage 的请求在明细中显示 unknown，不计入累计也不记为零；TUI 累计文案标明是“已回报用量汇总”，避免用户误以为包含所有成功请求。混合有/无 usage 的请求时，不把缺失值补零后再求和。

### 4. 窗口只从 exact-match model registry 取得，比例只表示请求输入占用

使用 provider metadata/native model registry 中按 `(provider, model)` 精确匹配的官方模型资料。静态目录条目保存厂商来源 URL 和核验日期，运行时查询一并提供给 TUI 和事件；官方资料不提供该字段、model alias/custom endpoint 无法精确对应时返回 unknown。禁止从 model 名称猜窗口，也不把 `DILU_CONTEXT_TOKEN_LIMIT` 映射成窗口。

上下文上限记录三种 scope：`input_only`（厂商明确只限制输入）、`input_output_total`（厂商明确输入、输出共享）、`unspecified`（厂商只公布“context window”数值，未说明是否含输出）。只有 `input_only` 可与请求 `input_tokens` 比较并计算 `input_window_ratio = input_tokens / context_window`；其他 scope 照常显示上限和口径标签，比例保持 unknown。比例可超过 1.0，不截顶。该比例只描述最近一次请求的输入占上限多少，不包含本次输出、也不代表会话当前上下文占用；UI 与文档不得把它标成“当前上下文占用”或“剩余上下文”。上下文占用估算需要输入+输出+后续消息，属于另一项能力。

已核对的官方口径示例：Anthropic Models API 提供 `max_input_tokens`（明确是输入上下文上限）与 `max_tokens`（单次输出参数上限，不能当上下文窗口）；Gemini 文档明确 Gemini 4 的 1,048,576 token 窗口由输入、thinking 与输出共享，而 Gemini 3 / 2.5 是输入与输出分开限额，模型 API 同时给 `inputTokenLimit` / `outputTokenLimit`；OpenAI 官方 model catalog 同时列 “Context window” 与 “Max output”，但页面没有说明 context window 是否含输出，因此没有额外说明的条目一律记 `unspecified`，不靠经验判成合计口径。

七项目核对也确认“上下文占用”不能由这个比例替代：pi、Kimi、Step 用最后一条有效 provider usage 作锚点再估算尾部消息；MiniMax 还会调用远程 token 计数、校准工具 schema 开销；ZCode 把窗口水位存在会话状态里，并在压缩边界重置。它们都把它与请求用量/计费账本分开，因此本变更仍只做“最近请求输入占上限比例”，上下文占用估算若需要另立变更。

替代方案：启动时逐次调用厂商 model-list/billing API。它会引入额外网络请求、凭据和可用性依赖；OpenAI model-list 本身也不含所需 context-window 字段。把“Context window”一律当输入输出合计则会把未说明口径的厂商资料误判为不可计算或错误分母。

### 5. 复用 provider_completed 事件作为唯一跨层摘要

扩展现有 provider-completed payload，保留 model、`duration_ms` 和 output token 兼容字段，增加 `provider_id`；有 provider usage 时增加 optional `usage_summary`，字段包含 `input_tokens`、`output_tokens`、`total_tokens`、可选的 `cache_read_tokens`/`cache_write_tokens`/`cache_write_1h_tokens`/`reasoning_tokens`、`cache_read_ratio`、`context_window`/`context_window_scope`/`input_window_ratio`、请求耗时与 `request_average_output_tokens_per_second`。所有数值都来自 provider usage 或精确模型 metadata；未知字段省略或标 unknown，不填零。audit、JSONL 和启用后的本地 trace 共用同一份结构。TUI backend 只接收摘要，不接触 prompt/response 原文。JSONL 新增字段均为 optional，`schema_version` 保持 1。

每次成功返回的 provider 调用各生成一条摘要并各计一次：一个回合内的工具续步、成功重试、压缩摘要调用和子代理调用都不合并或只保留最后一次。当前实现中 `Provider::complete` 失败直接返回 `ProviderError`，不携带 usage；失败/中止请求的已产生用量不在本变更统计，若要做需另改错误契约与失败事件，已列为非目标。本次运行的逐请求记录和累计值保存在 TUI 进程内，不写入 session journal。子代理回合的 provider_completed 与父会话走同一事件流（audit 的父子回合场景已覆盖），TUI 明细与累计同样计入子代理回合，行内以 provider/model 区分，不另设隔离口径。最近请求摘要只描述最近完成的那次请求，不冒充“全会话当前上下文”。audit 继续使用既有本地文件并遵守 append-only；不会新增统计数据库或远端导出。

替代方案：在 TUI 和 CLI 各自重新计算指标。它们容易在 cache 分母、token 归一化和模型窗口上产生不同口径；额外 journal record 则会扩大存储迁移范围。

### 6. 区分整次请求速率和生成 TPS

沿用当前完整请求耗时，显示 `output_tokens / request_duration` 作为整次请求平均输出速率；其中 output 是包含 reasoning 的完整计费输出（若有明细分项也不另加）。耗时是发起 provider 请求到收到完整响应的墙钟区间（单调时钟），包含连接、排队、首 token 等待、网络传输和生成，不包含前后工具执行。它因此不能标为 generation TPS。TTFT 与生成阶段 TPS 暂时 unknown；增加这两项需要支持 SSE/streaming chunk timestamps，并处理 partial response、工具调用增量和中断，另立 change。

替代方案：直接把输出数除以完整请求耗时标成 TPS。这样会把网络等待混进模型生成速度，并造成与支持 streaming 的工具之间错误比较。

### 7. TUI 用短摘要加明细面板

底栏展示最近一次请求的 model/input/output；未返回的值显示 unknown。`Ctrl+O` 打开当前运行明细，列出逐请求信息（含可用缓存读写、1 小时写、reasoning 子集和模型窗口口径）与按 provider/model 汇总的已回报用量。`Ctrl+U` 已用于 retract；`Ctrl+O` 当前没有绑定。`dilu run --format text` 不增加额外 stdout 内容，脚本通过 JSONL 取得结构化数据。明细面板不展示费用列。

替代方案：把所有统计塞进底栏。窄终端会挤压输入与状态，cache、窗口口径和多请求累计也不适合单行呈现。

### 8. 厂商目录静态内置：存放、范围与维护

模型窗口资料作为编译进 `dilu-providers` 的静态目录条目存在（按 provider 分表），运行时经 `Provider::metadata()` / `ModelRegistry` 精确查询；不做配置文件扩展，也不做启动时或运行时网络刷新（决策 4 已排除网络方案）。条目除窗口数值外，携带口径 scope（`input_only` / `input_output_total` / `unspecified`）、来源 URL 与核验日期，随 `ModelMetadata` 一并传给事件与 TUI。

初始范围只收录各内置 provider 官方文档明确公布窗口、且当前在售的少量常用模型（每家 3–5 个），宁缺毋滥：没有精确厂商条目就 unknown，不为凑数采用社区目录。本变更不内置价格表，`ModelMetadata` 的 pricing 保持 unknown（现有 requirement 允许未知）。用户自定义条目不在本 change 内——custom endpoint/alias 一律 unknown（与 proposal「不增加另一套配置机制」一致）；确有需求再以配置覆盖扩展，记为后续 change 候选。

目录没有自动更新通道：条目过期不阻断请求，靠随条目展示的核验日期暴露可信度，翻新条目走普通代码改动随版本发布。`input_output_total` 与 `unspecified` 都照常显示上限并带口径标记，但不计算 `input_window_ratio`——只有厂商明确 input-only 时 input / 上限才有直接意义。

替代方案：目录放配置文件由用户维护。它更贴配置驱动定位，但让「开箱即用」依赖用户手工录入厂商资料，首版也没有证据表明用户会维护它；先静态内置是务实的默认，配置覆盖作为显式后续项而不是本 change 的暗桩。

### 9. 费用估算已拆到独立变更 `usage-cost-estimation`

本变更不做费用；费用侧已立项为 `openspec/changes/usage-cost-estimation/`，依赖本变更的用量摘要先落地。2026-12-29 核对的官方计费规则显示，单一“输入/输出/缓存读/缓存写”四价表无法可靠估算当前主流 provider 的实际费用：

- Anthropic prompt caching 的写入倍率依缓存时长而变（5 分钟 1.25x、1 小时 2x），usage 有对应 TTL 明细；读取倍率随模型不同（0.025x / 0.05x / 0.1x）；不同模型还有长上下文分档。
- OpenAI 有 `cached_tokens` 与 `cache_write_tokens` 且缓存写再分 30 分钟 / 12 小时 TTL、不同倍率；另有短/长上下文分档（例如输入超过 272k 后整次按长价）、服务档位（Flex/Batch/优先级等）和区域价差，同一份 usage 在不同请求设置下费用不同。
- Gemini 的显式缓存有存储时长费用，隐式与显式缓存价格不同；thinking token 按输出计费；官方还公布了未来生效的缓存写入价格变化，静态表会随时间失真。
- DeepSeek 输入按缓存命中/未命中分价，输出另价，并存在峰谷时段价（工作日固定 UTC 时段倍率），实际请求时间属于计费输入。
- 工具调用、服务端工具请求次数可能另有计费，usage 中未必以同类 token 体现；账号余额和订阅额度只能查询 provider 接口。

因此费用 change 需要先定义“计费档位/缓存 TTL/请求时间/上下文分档/服务层”等条件如何选择（从请求配置读取，缺失则费用 unknown），再定义价格目录和估算精度；在无法确认适用档位时显示估算反而误导用户。本变更先把 provider token、缓存、上下文、耗时与速率做准，费用作为明确的后续项。

### 10. 参考实现核对结论（七项目，2026-12-29）

对照了 pi、OpenCode、CC Switch、Kimi Code、Step Code、ZCode 与 MiniMax-Code 的 token 计算源码（本地未入库副本在 `extract/`，核对提交见各自仓库）：

- **pi**：`packages/ai/src/providers/*` 归一为 `Usage`（input 不含缓存、cacheRead/cacheWrite 单列、output 含 reasoning）；footer 用量来自 provider usage，上下文百分比由独立 `getContextUsage()` 用最新 usage 锚点加尾部估算，只服务上下文展示/压缩。
- **OpenCode**：`Usage` 契约规定 `inputTokens` 含缓存读写、`outputTokens` 含 reasoning，并保存非重叠细分；`session/usage.ts` 只落账 provider 用量，`context-usage.ts` 的估算独立；缓存命中率 `cache.read / (input + read + write)`，其中 input 为非缓存输入。
- **CC Switch**：按应用类型保留协议原始语义后换算，全缓存命中（input=0 但 cacheRead>0）仍记录，全 0 合成事件过滤；`Decimal` 定点计费、1 小时缓存写专门倍率。`cost <= 0` 回退目录价与自定义倍率是其代理聚合器取舍，不照搬。
- **Kimi Code**：`usage-completion.ts` 缺失 usage 时本地补全但标 `source:'estimated'/'partial'`，与真实数据区分；`context-usage.ts` 用权重估算（CJK 权重明显高于 ASCII）并从最新 usage 锚点加尾部，只服务上下文。其用量估算明确标源，本变更选择连用量估算也不产生。
- **Step Code**：`usage-totals.ts` 把 provider 用量归一为“完整输入 + 输出”，对非负整数、溢出、子集和非法 usage 做显式校验并记 invalid/missing，不用坏值累加；`calculateContextTokens` 与上下文估算独立，footer 成本来自模型层，不重算厂商字段。
- **ZCode**：AI SDK v6 的 `inputTokens` 已含缓存读写，`normalizeUsage` 直接透传可选字段；`model/index.ts` 从完整 input 推导输入窗口，明确再加 cacheRead 会双算；失败请求已报告的消耗仍记账，但上下文水位取最新成功 assistant 并跨压缩边界重置。
- **MiniMax-Code**：SDK 的 `totalTokens` 只含 input+output、不含 cache；`extractAssistantUsage` 对显式 0 原样保留、缺失才省略，`cacheWriteUnreported` 允许缓存写不展示但总数仍成立，稀疏后续事件不擦除已知字段；另有远程 token 计数与工具校准，均属独立上下文计量子系统。

由此确定并复核本变更的取舍：采用“total=input+output、input 含缓存、output 含 reasoning、缓存/reasoning 为可空子集”的稳定契约；不信任跨厂商不统一的原生 total，不重复加子集；只在适配器层处理差异并校验数值、子集与累计溢出；统计只采用成功返回的 provider 回报值，不生成任何本地估算用量；失败请求用量因当前错误契约不携带 usage 而留作明确后续项；上下文占用估算与费用都不混入本能力。

## Risks / Trade-offs

- [第三方 compatible 端点不回 usage 时 TUI 只显示未知] → 显示 unknown 并保留请求明细，不用本地字符估算伪装成厂商计量；确有需要时另做明确标注的上下文估算。
- [厂商 model 文档会变，alias 可能过期，口径可能未说明] → 目录记录官方来源、核验日期与三态 scope；无精确匹配或口径不可比时显示 unknown 或不计算比例，不阻断请求。
- [不同 provider 的 output token 语义包含范围不同（thinking/reasoning）] → 归一化契约固定为包含 reasoning，并要求子集不超过总数；UI 不承诺跨厂商严格可比。
- [provider 原生 total 与归一化总数不一致] → 不采用原生 total 作总数，总数只由归一化 input + output 推导；适配器 fixture 用“原生 total 不含缓存”用例锁住口径。
- [audit 与 JSONL 新增数字字段可能影响旧消费者] → 字段全部 optional、只增不删、保持 schema version 1；不加入内容字段。
- [请求平均速率可能被误读成模型 TPS] → UI 与字段名明确写 request-average，并且不输出 TTFT/generation TPS。
- [长时间运行的 TUI 累积明细占用内存] → 只保存紧凑数字记录，不复制 prompt、response 或 tool payload；退出进程即释放。

## Migration Plan

1. 先统一 `TokenUsage` 与观测用 usage record（含缓存写、1 小时写、reasoning 子集与校验），再增加 provider/model metadata 数据，扩展 `provider_completed` 的 optional summary fields。
2. 让 audit、JSONL 和 TUI 消费同一份事件摘要；旧 JSONL 消费者继续读取已有字段。
3. 不迁移 session journal，不回填历史事件。回滚时可移除 TUI 展示并忽略新 optional event fields；已有会话文件不需变换。

## Research References

- pi 用量 footer 与 `/session`：[Usage](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/usage.md)；源码 `packages/ai/src/providers/*`、`packages/coding-agent/src/core/compaction.ts`、`packages/coding-agent/src/modes/interactive/components/footer.ts`
- OpenCode 统计命令：[CLI commands](https://opencode.ai/docs/cli/commands)；源码 `packages/ai/src/schema/events.ts`、`packages/core/src/session/usage.ts`、`packages/core/src/session/context-usage.ts`
- CC Switch usage 文档与源码：[Usage](https://github.com/farion1231/cc-switch/blob/main/docs/user-manual/en/4-proxy/4.4-usage.md)；源码 `src-tauri/src/proxy/usage/parser.rs`、`calculator.rs`、`services/session_usage_{pi,opencode}.rs`（核对提交 c8ee9d0）
- Kimi Code：`packages/core/src/llm/usage-completion.ts`、`context-usage.ts`；provider usage 估算标 `estimated/partial`，上下文估算独立（核对提交 `2b84ca75c8`）
- Step Code：`packages/coding-agent/src/core/usage-totals.ts`、`compaction/compaction.ts`、`cache-stats.ts`（核对提交 `8237579e`）
- ZCode：`apps/zcode-cli/packages/contracts/src/model/index.ts`、`packages/adapters/src/model/runner-normalization.ts`、`packages/core/src/runtime/methods/turn-model-step-usage.ts`（核对提交 `9ae5bf2f`）
- MiniMax-Code：`packages/code-sdk/src/types.ts`、`packages/agent-core/src/event-bridge/converters.ts`、`packages/agent-modules/goal/src/types.ts`、`packages/agent-modules/context-manager/src/token-estimator.ts`（核对提交 `9f1b9c7c`）
- 账户余额、cache read/write 与成本统计：[Magpie](https://github.com/yetone/magpie)
- Anthropic model limits：[Models API](https://platform.claude.com/docs/en/api/models-list)
- Anthropic prompt caching 与价格：[Prompt caching](https://platform.claude.com/docs/en/build-with-claude/prompt-caching)、[Pricing](https://platform.claude.com/docs/en/about-claude/pricing)
- Gemini tokens、上下文窗口与 usage 字段：[Tokens](https://ai.google.dev/gemini-api/docs/tokens)、[Models API](https://ai.google.dev/api/models)
- Gemini caching 与价格：[Caching](https://ai.google.dev/gemini-api/docs/caching)、[Pricing](https://ai.google.dev/gemini-api/docs/pricing)
- OpenAI model catalog / limits：[Models](https://developers.openai.com/api/docs/models)
- OpenAI 响应 usage 字段：[Create a response](https://developers.openai.com/api/reference/resources/responses/methods/create)
- OpenAI prompt caching 与价格：[Prompt caching](https://developers.openai.com/api/docs/guides/prompt-caching)、[Pricing](https://developers.openai.com/api/docs/pricing.md)
- DeepSeek usage、缓存拆分与峰谷价：[Chat Completions](https://api-docs.deepseek.com/api/create-chat-completion)、[Pricing](https://api-docs.deepseek.com/quick_start/pricing)
- provider streaming references used to bound the non-goal: [Anthropic streaming](https://platform.claude.com/docs/en/build-with-claude/streaming), [OpenAI streaming](https://developers.openai.com/api/docs/guides/streaming-responses), [Gemini streaming](https://ai.google.dev/gemini-api/docs/text-generation#streaming-responses)
