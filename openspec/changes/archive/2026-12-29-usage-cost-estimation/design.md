# Design

## Context

See `proposal.md` and `usage-observability` for the base usage summary. 该变更提供逐请求归一化 provider token：`input_tokens` 包含缓存读写，`output_tokens` 包含 thinking/reasoning，缓存读、缓存写、1 小时缓存写与 reasoning 是可选子集；并记录请求时间与精确匹配的模型 metadata，但有意不包含费用。本变更只增加费用层，不重新定义 token 或窗口口径，也不估算 token。

2026-12-29 核对的官方计费规则说明单一“输入/输出/缓存读/缓存写”四价表不够：

- Anthropic：缓存写入倍率随 TTL 变化（5 分钟 1.25x、1 小时 2x），不同模型缓存读取倍率不同（0.025x / 0.05x / 0.1x），并有长上下文分档。
- OpenAI：缓存写入按 30 分钟 / 12 小时 TTL 分倍率，输入有短/长上下文分档（例如超过 272k 后整次按长价），还有 Flex/Batch/优先级等服务档位与区域价差。
- Gemini：显式缓存按 token-hour 收存储费，隐式与显式缓存价格不同，thinking 按输出计费；缓存写入价格也可能随日期调整。
- DeepSeek：输入按缓存命中/未命中分价，另有工作日固定 UTC 时段倍率。

## Goals / Non-Goals

**Goals:**

- 用结构化的“价格规则 + 适用条件”表达厂商公开计费资料，条件不全时拒绝给数。
- 从 provider token 子集推导非重叠计费单元，保证缓存读写与 reasoning 不重复计费。
- 生成可追溯的本地费用估算：价格来源、核验日期、币种和实际匹配的计费条件随记录保存。
- 让事件、JSONL、trace 和 TUI 使用同一份费用摘要；JSONL 保持向后兼容。

**Non-Goals:**

- 账单 API、余额/额度查询、实际扣费对账或发票。
- 对缺少 usage 的请求本地估算 token 再算费用；缺少计费所需 token 时费用保持未知。
- 运行时联网刷新价格、汇率换算、税费计算和自定义价格覆盖；这些需要各自的变更设计。
- 历史事件回填、跨进程费用报表或新的费用数据库。

## Decisions

### 1. 费用摘要只消费 usage 摘要，不重新计数

费用计算接收 `usage-observability` 产出的逐请求 provider 用量摘要和模型元数据，不读取原始响应文本，也不重新估算 token。token 缺失时费用保持 unknown。

替代方案：在费用模块重新解析 provider 响应或本地估算 token。这样会形成两套 token 口径，前者重复解析易漂移，后者会把估算误差包装成账单金额。

### 2. 计费单元必须非重叠，直接由 provider 子集推导

按厂商计费口径把归一化 usage 拆成不重叠的计费单元：

- 未缓存输入 = `input_tokens - cache_read_tokens - cache_write_tokens`。
- 缓存读取 = `cache_read_tokens`，按缓存读单价计费。
- 缓存写入 = `cache_write_tokens`；当厂商对 TTL 单价不同时，用 `cache_write_1h_tokens` 分成 1 小时写与其余写入分别计价；没有对应 TTL 拆分且无法从协议确定时费用 unknown。部分网关把缓存写并入总输入却不单列缓存写，即使总输入已知，也不能把未知缓存写当成 0 或全部按普通输入计价，费用保持 unknown。
- 输出 = `output_tokens`；其中 `reasoning_tokens` 已包含在输出计费内，不再单独加价，除非厂商明确把某种 reasoning 单列且顶层 output 不含它（当前适配器已把此类值并入 output）。
- 显式缓存存储费若按 token-hour 计费，使用缓存的独立存储时长条件；无法确定时长时费用 unknown。
- 所需字段缺失，或 usage 不满足 `usage-observability` 的子集不变量时，费用 unknown，不用饱和减法或零值糊过去。

替代方案：直接用 `input_tokens × 输入单价 + cache_read_tokens × 缓存读单价 + cache_write_tokens × 缓存写单价`。这样会重复计算缓存部分；必须先扣出未缓存输入。也不能把 reasoning 再加到输出上。

### 3. 价格由“规则集合 + 条件”组成，不保存一个扁平四元组

每条价格规则包含精确匹配的 provider/model、币种、核验日期、来源 URL，以及该规则适用的计费条件（输入/输出/缓存读写单价、缓存 TTL 倍率、上下文分档阈值、服务档位、时段倍率或显式缓存存储时长费率）。匹配时必须拿到请求实际使用的条件；规则声明某条件会改变价格而请求条件未知时，该规则不适用，费用为 unknown。首版只纳入能从请求配置、响应 usage 或请求时间观察到的条件，不推测请求未携带的服务档位或区域。

示例：请求使用 Anthropic 1 小时缓存写入但未知缓存 TTL 时不能按 5 分钟档计；DeepSeek 请求缺少请求开始时间时不能默认按平价时段计；OpenAI 服务档位未知时不能默认按标准档计。

替代方案：为每个模型维护一张固定单价表。它无法表达 TTL、上下文门槛、时段和服务档位，且出错时用户看不出用了哪档价格。

### 4. 必要计费条件齐全且 token 拆分完整才可估算

费用估算至少需要：精确模型对应的完整价格规则、所有会改变该请求价格的请求条件、上述非重叠计费单元所需字段。若 provider 对缓存命中/写入使用不同单价，则缓存读取与写入字段必须已知；缓存字段缺失时不能把全部 input 当普通输入计价，费用保持 unknown。提供商明确无缓存计费且规则声明不需要拆分时按该规则处理。上下文分档由 provider 回报的 `input_tokens` 判断；input 缺失则无法判档，费用 unknown。

替代方案：cache 字段缺失时按普通输入价格计算。这会在实际命中缓存时高估费用，违反“来源明确、未知不伪装”的原则。

### 5. 区分 provider 实际费用与本地估算

如果 provider 响应直接返回官方费用字段（如 OpenRouter 的 usage cost），记录为 `provider_reported`，不得再套本地价格表；金额直接使用 provider 值，包括合法的 0。否则按匹配规则计算并标 `local_estimate`。两者都保留原始 provider usage 摘要和请求标识；本地估算不得显示成实际账单或扣费金额。金额用美元和固定精度（十进制/整数最小单位）保存，避免浮点累计误差；展示时保留来源和估算标签。

替代方案：只信本地价格表而忽略 provider 返回费用。代理或聚合 provider 的自有计费规则可能与公开厂商价不同，应优先采用 provider 回报值。

### 6. 价格目录静态内置，保持与模型 metadata 同一扩展缝

价格资料与 `usage-observability` 的模型窗口资料一样，编译进 `dilu-providers`，通过精确 `(provider, model)` 查询；条目带来源 URL、核验日期与生效/失效日期。不做启动时或运行时联网刷新，不增加另一套插件或配置面。无法精确匹配、alias/custom endpoint、价格已过期或条目缺少请求所需条件时返回 unknown。自定义价格表作为明确后续项。

依赖价格条件的中国法定节假日日历同样编译进 `dilu-providers`，逐条记录国务院办公厅公布的年度放假日期及来源；按北京时间（UTC+8）判断请求开始日期以避免跨时区误判。日历只覆盖已公布年份（当前为 2025–2027）；未被覆盖的年份在高峰时段内返回 unknown，避免把未知节假日猜成高峰价；非高峰时段与周末的价格不依赖节假日事实，仍可确定。

替代方案：启动时向厂商价格页抓取。它引入网络、解析稳定性和生效时间不确定问题，也违背当前“本地默认、无远端依赖”的观测边界。

### 7. 费用摘要作为 `usage_summary` 的可选扩展

在现有 provider-completed 摘要中增加可选 `cost_summary`（是否实际费用、金额、币种、价格来源与核验日期、匹配的计费条件摘要）；没有可计算费用时省略或标 unknown，不填零。audit、JSONL 和启用后的本地 trace 复用同一结构；TUI 只消费该摘要，不在渲染时重新计算。明细中显示“估算”或“实际（provider）”、价格来源与关键档位，不做常驻底栏费用。JSONL 仍为 `schema_version: 1`，只增可选字段。

替代方案：只在 TUI 内实时算费用。这样 JSONL 脚本和审计看不到费用，且升级 UI 时可能悄悄改变历史口径；缓存计算结果也会与事件摘要不一致。

### 8. 参考实现核对（七项目，2026-12-29）

- **pi**：`packages/ai/src/models.ts` 的 `calculateCost` 按模型价格档位计费，使用归一化 token 分项（input 不含缓存、cacheRead/cacheWrite 单列、output 含 reasoning）且不重复加；`cacheWrite1h` 按 `input` 的 2 倍单价处理。provider 返回成本时标记 `totalFromProvider`，否则本地估算。
- **OpenCode**：`packages/ai/src/cost.ts` 用带条件的定价规则和 `models.dev` 资料估算；`matches` 对未知事实返回未匹配并跳过规则，不默认套最低档；`packages/core/src/session/usage.ts` 的 `calculateCost` 按上下文分档选最大匹配档，provider `cost.source === "provider"` 优先（包括 0）。其存储层缓存与 reasoning 非重叠，不会重复计费。
- **CC Switch**：`src-tauri/src/proxy/usage/calculator.rs` 用 `Decimal` 定点算术，按应用语义扣出未缓存输入，Anthropic 1 小时缓存写按专门倍率计费，支持时段/倍率配置；`cost <= 0` 会回退目录价，是其代理聚合器的取舍，本变更不照搬（provider 明确回报的 0 视为实际费用）。
- **Step Code**：`usage-totals.ts` 按归一化完整 input + output 累加且拒绝非法/溢出用量，模型层 `cost.tiers` 表达长上下文分档；费用只消费已校验的归一化用量。
- **ZCode / Kimi Code**：ZCode 的 AI SDK v6 `inputTokens` 已含缓存读写，Kimi 只用 provider usage 落账（缺失时明确标 `estimated/partial`，不冒充计量）；两者都不把原生 total 直接当计费口径，Kimi 核心也没有本地美元估算，费用依赖服务端/上游字段。
- **MiniMax-Code**：SDK `totalTokens` 不含 cache，且 `cacheWriteUnreported` 表示部分路由把缓存写并入 input 却从不单列；计费必须从归一化分项推导并在缺字段时保持未知，不能直接拿 total 乘单价。

因此本变更采用：基于 provider 归一化后的非重叠计费单元计算、不信任跨厂商不一致的原生 total、缺少缓存写拆分时费用 unknown、Decimal 精度、规则缺条件时返回 unknown、provider 返回费用优先（含 0）。

## Risks / Trade-offs

- [厂商价格或条件变更导致目录过期] → 条目记录核验日期与来源，过期或缺条件返回 unknown；更新目录作为普通代码改动发布。
- [估算被误读为真实账单] → 始终显示 `local_estimate` 标签和价格来源，不让估算顶着 provider 实际费用呈现。
- [不同 provider 条件组合复杂] → 用显式条件匹配与缺条件拒绝代替默认值，必要时牺牲覆盖率换正确性。
- [JSONL 消费者看到新字段] → 全部 optional、保持版本 1，不删除或重命名字段；旧消费者忽略新对象即可。
- [计费单位与 token 子集不一致] → 费用计算前校验子集不变量和必要拆分，不一致或缺失时费用 unknown，不截断。

## Migration Plan

1. 等 `usage-observability` 归档并提供稳定的 provider usage 摘要与模型 metadata 后，先加入价格规则/条件模型和目录。
2. 增加非重叠计费单元推导与费用未知判定，再扩展 provider-completed 可选摘要，最后接入 JSONL、trace 和 TUI。
3. 不迁移会话 journal，不回填历史事件。回滚时忽略的前提是事件字段 optional；已有会话文件无需变换。

## Research References

- pi 计费实现：[pi repository](https://github.com/earendil-works/pi) (`packages/ai/src/models.ts`、provider usage 解析)
- OpenCode 计费与 usage：[OpenCode repository](https://github.com/anomalyco/opencode) (`packages/ai/src/cost.ts`、`packages/core/src/session/usage.ts`)
- CC Switch 计费实现：[CC Switch repository](https://github.com/farion1231/cc-switch) (`src-tauri/src/proxy/usage/calculator.rs`、`parser.rs`，核对提交 c8ee9d0)
- Step Code：`packages/coding-agent/src/core/usage-totals.ts`、`model-config.ts`（核对提交 `8237579e`）
- ZCode：`apps/zcode-cli/packages/contracts/src/model/index.ts`、`packages/adapters/src/model/runner-normalization.ts`（核对提交 `9ae5bf2f`）
- Kimi Code：`packages/core/src/llm/usage-completion.ts`（核对提交 `2b84ca75c8`）
- MiniMax-Code：`packages/code-sdk/src/types.ts`、`packages/agent-modules/goal/src/types.ts`、`packages/agent-core/src/event-bridge/converters.ts`（核对提交 `9f1b9c7c`）
- Anthropic prompt caching 与价格：[Prompt caching](https://platform.claude.com/docs/en/build-with-claude/prompt-caching)、[Pricing](https://platform.claude.com/docs/en/about-claude/pricing)
- OpenAI prompt caching 与价格：[Prompt caching](https://developers.openai.com/api/docs/guides/prompt-caching)、[Pricing](https://developers.openai.com/api/docs/pricing.md)
- Gemini caching 与价格：[Caching](https://ai.google.dev/gemini-api/docs/caching)、[Pricing](https://ai.google.dev/gemini-api/docs/pricing)
- DeepSeek pricing：[Pricing](https://api-docs.deepseek.com/quick_start/pricing)
