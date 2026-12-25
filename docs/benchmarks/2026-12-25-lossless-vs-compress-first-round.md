# 长上下文无损读 vs 自动压缩：首轮对照（Dilu 管线内）

日期：2026-12-25。前置：`paginated-read-file` change 已落地（read_file 分页：offset/limit 行窗口 + next_offset 游标 + total_lines），使大文件读取不再整调用失败。本文是 [评估口径](2026-12-24-long-context-assessment.md) 冻结后的第一轮实测，属于内部小样本管线验证，不是公开效率结论。

## 阵型

- **无损组（lossless）**：不设 context_token_limit；模型用 `read_file` 以 `limit=100` 行窗口翻页（按 `next_offset` 读到 `null`），全文原文进上下文。
- **自动压缩组（auto_compress）**：`with_context_token_limit(3000)`，超限时 `ProviderSummaryExecutor`（DeepSeek `deepseek-chat`，输入截断 24,000 字符 / 输出上限 2,048 tokens，失败回退本地摘要）接管。
- 两组共享同一问题、同一模型（`deepseek-chat`）、同一合成 haystack 文件（haywire 风格：散布噪声段落 + 一处事实针）。
- usage 口径：Meter 包装 provider 累计每次 `complete()` 的服务端 usage 之和（含工具轮次上下文重发），**不是单次峰值**；agent 通道与摘要通道分表（两个独立 Meter 实例）。

## 结果（DeepSeek 真端，2026-12-25）

| 样本 | 组 | 命中 | agent 输入 tok | agent 输出 tok | agent 调用 | 摘要通道 tok | 耗时 |
|---|---|---|---|---|---|---|---|
| 10k（10 KB / 231 行） | lossless | ✅ | 19,185 | 170 | 3 | — | 1.9s |
| 10k（同上） | auto_compress | ❌ 400 | 623 | 82 | 1 | 152/69 | 1.5s |
| 60k（158 KB / 1,480 行） | lossless | ✅ | 925,987 | 1,209 | 16 | — | 13.4s |
| 60k（同上） | auto_compress | ❌ 400 | 620 | 86 | 1 | 153/72 | 2.5s |

- 两档 lossless 全部命中针事实：10k 答「云杉家具 / CT-2291」；60k 答「db-primary.internal:5432」（16 轮 × 100 行完整覆盖 1,480 行，无一跳行）。
- 摘要执行器本身工作正常（每档都产出了一次摘要，sum_in ~152 tokens），但 **auto_compress 组两个档位全部失败**，原因见下。

## 发现的缺陷（阻塞压缩组评测）

上下文压缩触发后，压缩视图保留了 assistant 的 tool_calls 消息，但把对应的 tool result 消息丢掉了（悬空 tool_calls）。DeepSeek 服务端校验消息序列，直接返回 HTTP 400 `provider request failed`。机制已用会话 JSONL + audit 记录实锤：

- 10k/60k 两档 auto_compress 的会话文件中，压缩后第一条 assistant 消息带 `tool_calls`，其后没有配对的 `tool` role 消息。
- 该缺陷是 [评估口径](2026-12-24-long-context-assessment.md) 中「无损组与有损组正确率一致才进入效率对比」判尺的直接反例：有损组当前**无法完成评测**，修复悬空 tool 消息是压缩路线成本评测的前置条件。

## 无损读的成本口径（仅 lossless 两档）

按非高峰输入 $0.15/M tokens 复算：

- 10k 全文直读：19,185 输入 tok ≈ **$0.0029**。
- 60k 全文直读：925,987 输入 tok ≈ **$0.14**。成本随「文件大小 × 翻页轮数」近似平方增长（每轮都重发已读上下文），16 轮翻页是主要放大器。
- 这组数字说明：翻页读让大文件**可读**（不再整调用失败），但把全文灌进上下文的代价在大文件档位快速上升；压缩路线若修复后可用，才是大文件档的成本解法。此对照留给缺陷修复后补测。

## 范围与限制

- 合成 haystack 小样本（10 KB / 158 KB 两档），非 RULER / LongMemEval / ContextBench 官方集；不产生任何「的卢基准分数」。
- 首轮单次运行，无重复抽样与方差；needle 命中即算成功，未做多跳推理题。
- 摘要通道 24,000 字符输入截断的既有口径不变（见 [评估口径](2026-12-24-long-context-assessment.md)）。
- 探针工程在 `/tmp/dilu-bench/probe`（仓外，未入库）；产物 `/tmp/dilu-bench/s2/`。
- 总费用：本轮 4 次运行合计约 **$0.15**（远低于 $20 止损线）。

## 下一步

1. 新开 change 修「压缩后悬空 tool_calls」（保留 tool result 或成对丢弃 tool_calls），属压缩管线缺陷，修复后压缩组才可评测。
2. 缺陷修复后补跑 auto_compress 两档，填上本表缺口，再决定是否扩官方数据集抽样。
