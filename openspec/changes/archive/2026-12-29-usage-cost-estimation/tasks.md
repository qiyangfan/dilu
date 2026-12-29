# Tasks

## 1. 价格规则与计费条件

- [x] 1.1 在 `dilu-providers` 增加结构化的价格规则与适用条件类型（TTL、上下文档位、服务档位、时段、显式缓存存储费率等可观察条件），为精确匹配、缺条件、过期条目和 custom endpoint 先写测试；验证只有全部条件满足才返回可用价格规则
- [x] 1.2 为初始少量内置模型录入带来源 URL、核验日期和档位条件的官方价格资料；验证 Anthropic 5 分钟/1 小时缓存写倍率、OpenAI 长上下文、Gemini 显式缓存存储费、DeepSeek 峰谷时段分别按条件匹配，缺条件时为 unknown
- [x] 1.3 固定价格目录过期与未知口径：测试超过核验有效期、alias、未登记模型和 custom endpoint 均不生成费用，且不采用其他模型或其他档位价格

## 2. 费用计算与来源

- [x] 2.1 先写测试再实现非重叠计费单元推导：未缓存输入 = input − cache_read − cache_write，缓存写按 1 小时子集拆分，输出用含 reasoning 的 output 一次计费；验证 Anthropic 缓存读/写/1 小时写、OpenAI/DeepSeek reasoning 不重复计费，缓存写并入 input 却未单列、原生 total 不含缓存、缺字段或子集不合法时费用为 unknown
- [x] 2.2 实现费用摘要生成与优先级：provider 回报费用（含 0）优先标为 `provider_reported`，否则按匹配规则计算本地估算并标 `local_estimate`，保留币种、价格来源与核验日期；验证估算不冒称账单，缺计费条件、缺 token 拆分、过期目录时费用为 unknown
- [x] 2.3 实现金额精度与累计汇总规则，按固定精度（十进制/整数最小单位）保存美元金额并避免浮点累计误差；验证单次、多请求汇总和零费用/零 token 场景

## 3. 事件、JSONL 与 trace 透传

- [x] 3.1 扩展 provider-completed 的可选 `cost_summary`，由 audit、JSONL 和启用后的 trace 复用；验证无费用时不填零或省略字段，且 JSON 不含 prompt、response、工具参数或凭据
- [x] 3.2 验证 `dilu run --format jsonl` 保持 `schema_version: 1`、既有字段与事件顺序不变，只增加可选费用字段；确认 `--format text` stdout 仍只有回答

## 4. TUI 展示与文档

- [x] 4.1 在 `Ctrl+O` 明细面板增加费用详情，显示估算/实际标签、金额币种、价格来源与关键计费档位；验证费用未知时显示未知、不占用底栏常驻空间、不影响 prompt 与 transcript
- [x] 4.2 更新用户文档和 JSONL 字段说明，写明费用估算不等于账单、缺少计费条件或 token 拆分时显示未知、缓存与 reasoning 不重复计费、价格目录核验日期与币种限制

## 5. 集成验收

- [x] 5.1 增加贯穿价格规则、provider usage 摘要、事件、JSONL、trace 和 TUI 的集成用例，覆盖 provider 实际费用（含零）、完整本地估算、缓存 TTL 拆分、缓存写未单列、原生 total 口径差异、reasoning 不重复计费、缺价格、缺档位条件、缺 token 拆分和过期目录；验证所有层显示同一口径
- [x] 5.2 运行 `openspec validate usage-cost-estimation --strict`、`cargo test --workspace --locked`、`make check` 和 `git diff --check`；通过后记录验收摘要

## Workflow follow-up

- 本变更依赖 `usage-observability` 先归档；不与 `usage-observability` 同时归档。实现和评审完成后按 OpenSpec 流程归档此 change；本轮执行任务清单，不归档。
