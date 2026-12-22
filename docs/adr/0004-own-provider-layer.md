# ADR-0004：四协议模型直连层自研

- 状态：已接受（2026-12-22）
- 依据：立项报告 §四I（★ 四协议直连层自研）、§七 适配层；技术附录-安全与协议 §七

## 决策

模型接入层自研，覆盖四类事实标准协议 + 本地端点：

1. Anthropic Messages 格式
2. OpenAI Chat Completions 格式
3. OpenAI Responses（新接口）
4. Gemini

配套：模型注册表逐模型声明能力档位与窗口/价格元数据；每协议独立适配测试进 CI；
**计量字段归一化契约**——缓存读/写/未命中 token、输入/输出 token、TTFT 与流式时间戳
（供 TPS 计算）在直连层归一为统一字段，四协议原文口径不外泄（Anthropic
`cache_read/creation_input_tokens`、OpenAI `prompt_tokens_details.cached_tokens`、
Gemini `cachedContentTokenCount` 各自映射）；归一化缺字段的协议按「查不到」置空，不猜。
服务端压缩端点（Anthropic Compaction API / OpenAI `/responses/compact`）作为压缩执行器的
可插拔实现之一（ADR-0007）。

理由：opencode 已验证「从第三方库换自研多协议层」路线可行；统一 SDK 会把厂商协议差异
糊在第三方抽象里，与模型中立立场（协议能力对等是验收项）冲突。

## 被否决的备选

- **第三方统一接入 SDK**：单点依赖 + 中立性风险（SDK 演进由他人掌握），否决。
- **一切经 MCP 化的模型访问**：协议差异照样要处理，多一层间接，否决。

## 翻转触发条件

- 某协议出现维护良好、治理中立、Rust 原生的统一接入层 → 评估整体搬用（按搬代码纪律审许可）。
- 新协议成为第五个事实标准 → 以注册表适配器加入，不需推翻本篇。

## 后果

- providers crate 独立；协议适配测试是测试先行域（宪法 Article 9）。
- 中途不换模型不换密钥的缓存纪律由调用层保证（技术附录-压缩 §五.6）。
