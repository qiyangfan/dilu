# Proposal

## Why

`usage-observability` 已把 token、缓存、上下文窗口、耗时和速率做成只来自 provider 的归一化统计，并明确把费用估算拆出：费用不是“token 乘固定单价”能可靠推导的数字。缓存写入倍率随 TTL 变化，长上下文有分档，OpenAI 有服务档位与区域价差，DeepSeek 有峰谷时段价格，Gemini 显式缓存还按存储时长计费。没有独立的计费条件模型，估算结果会看似精确却可能算错。

本变更单独立项，为后续费用估算定义计费条件、价格目录、缺失时保持未知的规则，以及 TUI、JSONL、审计事件与本地 trace 的展示和透传口径。它依赖 `usage-observability` 先落地归一化 usage 摘要和模型元数据。

## What Changes

- 新增 `usage-cost-estimation` 行为契约：费用记录标明是 provider 回报的实际费用还是本地估算，并记录价格来源、核验日期、币种和参与计算的计费条件。
- 费用只基于 `usage-observability` 的 provider token 口径计算，不重新解析响应、不估算 token：未缓存输入 = 总 input − 缓存读取 − 缓存写入；缓存写入按 TTL 拆分计价（价格不同时）；输出直接使用含 reasoning 的 `output_tokens`，reasoning 与缓存子集不重复计费。
- 在 `dilu-providers` 的模型价格资料中增加结构化计费档位，描述输入/输出/缓存读/缓存写单价，以及缓存 TTL、上下文分档阈值、服务档位、时段倍率等适用条件。首版只建模能从请求配置或 provider usage 观察到的条件；缺少条件或所需 token 拆分时费用显示未知，不按默认档位代算。
- 当 provider 没有返回实际费用时，用公开价格资料生成可选的本地估算；估算不得冒称账单金额。
- `provider_completed`、`dilu run --format jsonl`、启用后的本地 trace 透传同一份可选费用摘要；JSONL 保持 `schema_version: 1`，只增加可选字段，不写 prompt 或 response 原文。
- TUI `Ctrl+O` 明细面板增加费用列/详情，显示估算标签、币种、价格来源与匹配档位；费用未知时明确显示未知，不占用底栏常驻空间。

## Capabilities

### New Capabilities

- `usage-cost-estimation`: 定义计费条件解析、基于 provider token 的费用计算、价格来源、未知处理与展示口径。

### Modified Capabilities

- `model-providers`: 价格 metadata 扩充为带适用条件的计费档位，并保持精确匹配与未知语义。
- `headless-runner`: JSONL provider lifecycle 事件增加可选费用摘要。
- `interactive-tui`: 明细面板展示费用估算与来源，未知时不伪造数值。

## Non-goals

- 查询账号余额、订阅额度或 provider 账单接口；费用估算不等于账单核对。
- 对缺少 provider usage 的请求本地估算 token 再算费用；token 缺失时费用保持未知。
- 新增 provider streaming、TTFT 或生成速率口径；沿用 `usage-observability` 的请求平均输出速率。
- 新建跨进程费用数据库、历史报表或统计命令；费用随当前运行用量摘要展示。
- 运行时抓取实时价格或汇率、换算币种、计算税费；价格目录随版本发布并记录核验日期，首版仅支持厂商公布的美元价格。
- 用户自定义价格表或覆盖规则；custom endpoint 和无法精确匹配的模型保持未知，配置覆盖若需要另立变更。
- 修正或回填已有的历史用量事件；旧会话没有费用数据。

## Impact

- 依赖顺序：先归档 `usage-observability`，再实现并归档本变更；复用其逐请求 provider usage 摘要与 `ModelRegistry`。
- 代码边界：`dilu-core` 的计费条件与费用摘要类型/事件，`dilu-providers` 的结构化厂商价格资料，`dilu` 的 JSONL、trace 与 TUI 展示。
- 对外数据：JSONL `schema_version: 1` 只新增可选费用字段，不删除或改变既有字段；audit 与 trace 继续只写本地摘要。
- 受影响 ADR：ADR-0004（provider usage 归一化）、ADR-0007（缓存与上下文口径）、ADR-0016（统一事件 schema 与本地默认）。
- 无新增依赖；无法确认计费档位或缺少价格时费用保持 unknown，不猜测。
