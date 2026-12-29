# Proposal

## Why

Dilu 已经从 provider 响应解析 input/output 与部分 cache token，并记录请求耗时，但 TUI 和文本 CLI 看不到这些信息；`provider_completed` 事件也只带输出 token。现有 `TokenUsage` 已把 Anthropic 的缓存读写加总进总输入，但缺少缓存写入时长细分与 reasoning 明细，Gemini 的思考 token 也尚未并入输出，跨 provider 的 token 口径没有统一固定。用户无法判断请求用量、缓存情况和数值来源，模型窗口缺少可靠数据时也容易被本地压缩阈值误解。

本变更建立一套只采用 provider 回报值的逐请求统计，并在 TUI 和 JSONL 展示。token 缺失就显示未知，不把本地估算混入用量、事件、累计或速率；缓存数和模型窗口各自标清口径。

## What Changes

- 新增 `usage-observability` 行为契约，规定逐请求与本次运行累计用量、缓存比例、模型窗口、耗时和速率的口径。
- 统一 provider usage 归一化：`input_tokens` 是包含缓存读写的全部 prompt 输入，`output_tokens` 是包含 thinking/reasoning 的全部计费输出；缓存读、缓存写、1 小时缓存写和 reasoning 作为可选子集透出，累计时不再加一次。适配器校验子集不超过总数，不合法用量按协议错误处理。
- 固定内置 provider 的换算规则：Anthropic 原生 input 不含缓存，需要加总缓存读写；Gemini 的 `candidatesTokenCount` 不含思考 token，需要把 `thoughtsTokenCount` 并入输出；OpenAI、DeepSeek 顶层输出已含 reasoning，只保留明细、不重复相加。
- provider 没有返回某项 usage 时保持未知，不按字符数或字节数估算并在事件、累计或速率中使用；未回报用量的请求不计入 token 累计，也不记成零。provider 原生 total 是否含缓存随厂商而异，不直接采用，统一总数只由归一化 input + output 推导；非法数值、子集越界或累计溢出按错误/未知处理，不饱和截断。
- 每次成功返回的 provider 调用单独计量：同一回合的工具续步、成功重试、压缩摘要和子代理调用各计一次，不合并成最后一次或平均值。
- TUI 底栏显示最近一次请求的 provider 用量；通过未占用的 `Ctrl+O` 打开本次运行逐请求明细与已回报用量累计。
- `provider_completed` 与 `dilu run --format jsonl` 增加可选的 input/output/缓存明细/总量/上下文口径字段；不写入 prompt 或 response 原文。`--format text` 的 stdout 继续只输出回答。
- 启用本地 trace 时，将同一份可选用量摘要写入 provider-completed span；保持默认不启用，不增加远端导出。
- 模型窗口只接受精确匹配当前 provider/model 的厂商资料，并记录三种口径：仅输入、输入输出共享、厂商未说明；只有“仅输入”可计算请求输入占窗口上限的比例。该比例不是“当前上下文占用”，后者需要另做上下文估算。无可靠资料时显示未知。`DILU_CONTEXT_TOKEN_LIMIT` 仍是压缩守护阈值，不作为模型窗口。
- 当前同步请求可显示请求耗时和“整次请求平均输出速率”；该值不标成生成 TPS。TTFT 与生成阶段 TPS 需要 streaming 时间戳，不在本变更中实现。

## Capabilities

### New Capabilities

- `usage-observability`: 定义只来自 provider 的逐请求用量、归一化 token 口径、累计、缓存比例、上下文窗口、耗时与速率。

### Modified Capabilities

- `model-providers`: 扩展 usage 归一化字段与校验，固定缓存读写、1 小时缓存写、thinking/reasoning 的口径，以及模型窗口 metadata 的来源与 scope。
- `interactive-tui`: 增加最近请求摘要和逐请求用量查看入口。
- `headless-runner`: 在 JSONL provider lifecycle 事件中提供可选用量摘要，保留 text 输出契约。
- `audit-event-stream`: 扩展 provider_completed 的数值摘要字段，同时继续禁止请求和响应原文。
- `trace-subscriber`: 开启本地 trace 时，将同一份可选用量摘要写入 provider-completed span。

## Non-goals

- 对缺少 usage 的请求本地估算 token 并当作请求用量、事件数值、累计值或速率依据；也不做“当前上下文占用”的本地估算或远程 token 计数。压缩提示可继续使用内部估算，但不进入本能力的数据。七项目核对确认上下文占用需要独立的会话锚点、尾部估算或工具校准，不与请求用量混在一起。
- 计算或展示费用估算。费用受缓存 TTL 与写入倍率、长上下文分档、峰谷时段、服务档位和区域价差影响，已单独立项为 `openspec/changes/usage-cost-estimation/`，依赖本变更先落地。此次也不查询账号余额、订阅额度或 provider 账单 API。
- 统计 provider 请求失败或中止时已产生的 usage。当前 `Provider::complete` 的失败不携带 usage，要保留这部分用量需扩展错误类型与失败事件；本变更只统计成功返回的调用，不为此改动 provider 错误契约。
- 新建跨进程的用量数据库、历史报表或统计命令；TUI 汇总限于本次运行，audit 继续使用现有本地事件文件。
- 新增 provider streaming、TTFT 或真正的生成阶段 TPS；这次只显示整次请求平均输出速率，并明确标注计时口径。
- 增加遥测、远端导出、统计数据上传或新的第三方依赖。
- 增加用户自定义模型窗口配置或运行时网络刷新厂商目录；初始只内置少量官方明确公布的模型。

## Impact

- 代码边界：`dilu-core` 的 provider usage/metadata 与 lifecycle event，`dilu-providers` 的 usage 解析与静态厂商目录，`dilu` 的 runtime、TUI 和 JSONL 输出。
- 对外数据：JSONL `schema_version: 1` 只增加可选字段，不移除既有字段；会话 journal 格式不变。audit 与启用后的 trace 继续只写本地摘要，不含 prompt/response。
- 扩展缝：沿用 ADR-0016 的 native `Provider` trait 与 `ModelRegistry`；provider 实现提供其协议返回的 usage 和精确 model metadata，不增加另一套插件或配置机制。
- 受影响 ADR：ADR-0004（provider usage 归一化）、ADR-0007（上下文窗口与缓存口径）、ADR-0016（统一事件 schema、TPS/TTFT/cache 观测与本地默认）。
- 无新增依赖；provider/model 无精确厂商资料时保留 unknown，不猜测。
