# Tasks

## 1. 归一化用量与校验

- [x] 1.1 扩展 `TokenUsage` 与观测层 usage record，增加可选 `cache_write_1h_tokens`、`reasoning_tokens` 及逐字段 `Option` 观测记录；先写测试固定显式零值与缺字段区分，覆盖 DeepSeek `prompt_cache_hit_tokens=0` 保留为零、缺缓存字段保持未知、缓存写并入 input 但未单列时仍为 unknown
- [x] 1.2 统一各适配器归一化：Anthropic input 加总缓存读写、透出 1 小时缓存写与 thinking 子集；OpenAI Chat/Responses 读取缓存读/写与 reasoning 明细；DeepSeek 读取缓存命中/未命中与 reasoning 明细；Gemini 把 `thoughtsTokenCount` 并入 output 并记为 reasoning 子集；验证每类 response fixture 的 total = input + output 且子集不重复计数，含全缓存命中（原生 input=0、cacheRead>0）和原生 total 不含缓存的用例
- [x] 1.3 实现数值与子集校验：非负整数与范围校验、`cache_read + cache_write <= input`、`cache_write_1h <= cache_write`、`reasoning <= output`；验证异常响应按 provider 协议错误处理，非法值、累计溢出或异常子集不用饱和/回绕截成看似合理的值
- [x] 1.4 实现 cache ratio 的统一计算和零分母处理；验证读取比例、零命中、缺 cache 字段与 input=0 用例，分母不再加缓存读写
- [x] 1.5 验证没有 usage 或缺少 input/output 的响应在观测层保持 unknown，不生成估算 token、不记零、不计入累计
- [x] 1.6 验证每次成功 provider 调用单独计量：同一回合续步/成功重试、压缩摘要、子代理调用各保留一条摘要并各计一次，不合并；失败调用沿用现有错误路径，不新增错误 usage 契约

## 2. 厂商模型资料与窗口口径

- [x] 2.1 在 `dilu-providers` 内置静态厂商目录（每 provider 少量官方公布窗口的常用模型，含来源 URL、核验日期与三态 scope），经 metadata 查询接入运行时；验证已登记模型返回正确上限与 scope，alias/custom endpoint 和未登记模型为 unknown
- [x] 2.2 在事件和 TUI 口径中区分 `input_only`、`input_output_total`、`unspecified`：仅 input_only 计算 `input_window_ratio` 并标明只是请求输入占上限，另两种照常显示上限和口径但比例为 unknown；验证较高输入不截顶、不可比口径不冒充占用率
- [x] 2.3 验证 `DILU_CONTEXT_TOKEN_LIMIT` 仍只用于本地压缩守护；测试即使设置该值，缺厂商 model 上限时 TUI/事件也不会显示上下文窗口

## 3. 完成事件与 headless 输出

- [x] 3.1 扩展 provider-completed 摘要事件，加入 `provider_id` 与可选 `usage_summary`（token/缓存与 reasoning 子集/total_tokens/cache_read_ratio/context_window/scope/input_window_ratio/rate 字段），让续步、成功重试、压缩摘要和子代理调用共用同一摘要路径；先写事件测试，再验证 JSON 不含 prompt、response、tool 参数或凭据，未知字段省略或标 null
- [x] 3.2 让 `dilu run --format jsonl` 输出新增 optional 字段而保留 `schema_version: 1`；验证旧字段和事件顺序不变，并确认 `--format text` stdout 仍只有回答
- [x] 3.3 扩展 trace subscriber 消费同一份可选用量摘要；验证 trace 关闭时不写入，开启时含摘要且不含请求、响应或凭据原文

## 4. TUI 展示与说明

- [x] 4.1 将完成事件摘要传到 TUI 当前进程的用量状态，累计只汇总已回报用量并标明范围、计入子代理与压缩/摘要调用（与 audit 同口径）；验证新进程从空汇总开始，无 usage 请求显示未知且不按零计入，记录不含对话原文
- [x] 4.2 增加最近请求底栏摘要和 `Ctrl+O` 逐请求/累计明细面板；验证 unknown、缓存读写/1 小时写/reasoning 子集、长列表导航、开关面板前后 prompt 与 transcript 不变
- [x] 4.3 更新用户文档与 TUI 快捷键说明，写明 token 口径（总数含子集、子集不重复计数）、缺少 usage 显示未知、窗口三态口径与“请求输入占上限不是当前上下文占用”、整次请求平均速率不是生成 TPS，费用显示由 `usage-cost-estimation` 单独说明；按文档逐项核对 UI 和 JSONL 名称

## 5. 集成验收

- [x] 5.1 增加贯穿 provider response、事件、JSONL 和 TUI 的集成用例，覆盖各 provider 归一化、全缓存命中、原生 total 口径差异、缓存 missing/zero（含写入未单列）、无 usage 请求、同回合多次调用、unknown context、三种窗口 scope 和 reasoning 不重复计数；验证所有层看到同一计量口径
- [x] 5.2 运行 `openspec validate usage-observability --strict`、`cargo test --workspace --locked`、`make check` 和 `git diff --check`；全部通过后记录验收摘要

## Workflow follow-up

- 实现和评审完成后按项目 OpenSpec 流程归档此 change；本轮执行任务清单，不归档。
