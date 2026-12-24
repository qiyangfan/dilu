# 长上下文评测：当前可执行范围与缺口

日期：2026-12-24

## 结论

本次评测目标是比较的卢的原文上下文、无损处理与有损摘要，并记录正确性、输入/输出 token、耗时和费用。现有评测工具不能直接驱动的卢：它没有可供外部 runner 调用的无交互问答入口或摘要接口。直接把基准 runner 连到 DeepSeek，只能评测模型，不能把结果算成的卢能力。

因此本轮先冻结下列口径和资源边界；在加入专用评测适配器之前，不生成任何“的卢基准分数”或公开效率结论。

## 评测口径

固定模型：DeepSeek `deepseek-flash`。同一问题、系统提示、最大输出长度和评分器下比较：

1. **原文组**：完整原始上下文直接交给答题模型。
2. **无损组**：只做可逆的格式整理，不删消息、不改字节内容；核对重建结果与原文一致后再答题。
3. **有损组**：使用的卢现有摘要路径，记录摘要器是否截断、摘要 token 数和回退情况，再用同一答题模型回答。

每个样本记录数据集版本、样本 ID、模型名、提示词版本、上下文 token、摘要 token、答案正确性、首字延迟、总耗时、输入/输出 usage、实际费用、错误与重试数。原文组与无损组正确率应一致；不一致先查序列化或 token 截断，不进入效率对比。

**当前限制：** provider 摘要最多读取 24,000 个字符并最多输出 2,048 tokens；超过字符上限的长上下文会先被截断。因此现有摘要器不能代表 16K/32K-token 全量摘要实验。它能支持的比较必须把样本长度控制在输入上限以内，并单独报告字符数与实际 token 数。

## 三项基准的适用范围

| 基准 | 适合回答的问题 | 本轮可做的范围 | 当前限制 |
|---|---|---|---|
| RULER | 模型在不同长度和合成检索任务上的上下文能力 | 官方旧版 `main` 有 API runner，可作为标明为 legacy 的小样本模型冒烟；官方 `rulerv1-ns` 与 `rulerv2-ns` 最新流程走 NeMo-Skills | `main` 的评测说明已标为弃用；当前 v2 流程需 NeMo-Skills 和 vLLM、SGLang 或 TensorRT-LLM 等推理服务。Mac 上不能照官方 v2 流程复现。任何 RULER 分数都是模型级诊断，不是的卢摘要结果。 |
| LongMemEval-V2 | 长期记忆系统能否回答跨会话问题，并兼顾延迟 | 使用官方 small tier，按五类能力分层抽 10 题作管线试跑；需要单独实现将轨迹装入的卢、调用摘要并回传答案的适配器 | 官方集合有 451 道题，最大 haystack 约 115M tokens；内置 no-retrieval/RAG/其他方法不包含的卢。摘要调用、答题与评判需分开计费。 |
| ContextBench | 编码 agent 是否找到了并实际使用正确代码上下文 | 采用官方 verified subset（500 项）中的分层小样本；先接入轨迹格式，再跑评分器 | 这是代码上下文检索/使用评测，不是聊天摘要评测。当前没有的卢 runner 适配器或现成轨迹；单纯把模型连到官方 provider 不代表的卢参与。 |

LongMemEval-V2 选择官方最新版是为了覆盖长期记忆任务；ContextBench 选择 `EuniAI/ContextBench` 的代码 agent 基准，避免与同名的工单分类项目混淆。

## 下一步最小跑法

1. 新增只供评测使用的 runner-to-dilu 适配器，不改公开产品接口。它应能创建独立会话、导入基准上下文、选择原文/可逆格式整理/现有摘要执行器、提交问题并导出最终答案与 trace。记录文件须保留数据集原始 ID，不写入真实项目文件。
2. 先用 LongMemEval-V2 五类能力各 1 题验证数据映射与评分；确认没有读错题、丢会话消息或误把摘要失败算成正确后，再扩到每类 10 题。
3. RULER 若追求官方可比结果，最终按 `rulerv1-ns` 或 `rulerv2-ns` 的 NeMo-Skills 流程复现；旧版 `main` 只用于明确标记为 legacy 的诊断冒烟。官方新分支的 endpoint/模型服务兼容性尚未验证。
4. ContextBench 先用 verified 子集每类抽样，总计 10 个任务；每个样本保存 Dilu 工具轨迹供官方评分器解析。若轨迹解析失败，先修适配层，不计分。
5. 首轮只做内部小样本。结果稳定后再增加样本并生成公开效率报告；公开报告应明确模型、数据集版本、样本规模、环境、费用和限制。

## 费用控制

DeepSeek 官方页面在 2026-12-24 显示 `deepseek-flash` 每百万输入 token：非高峰 `$0.15`、高峰 `$0.30`；每百万输出 token：非高峰 `$0.60`、高峰 `$1.20`。费用公式为：

`(输入 token × 输入单价 + 输出 token × 输出单价) / 1,000,000`

价格可能变化。每个请求要读取服务端 `usage`，以实际 token 数和当前价复算；不把缓存命中假设计入预算。整个试跑内部止损线为 **20 美元**：启动前按样本和最大 token 上限估算；逐项记录累计费用；达到 15 美元暂停检查余量，达到 20 美元立即停止。LongMemEval 的判分器若只能使用另一付费 API，也计入同一止损线。

在适配器未存在、样本 usage 未测量之前，当前不能给出准确总费用；不启动完整 451 题、500 项或 RULER 全任务集。

## 已查实的实现事实

- `SummaryExecutor` 是进程内 Rust 接口，不是 HTTP 服务；的卢 CLI 也没有非交互基准问答命令。
- provider 摘要拼接最多 24,000 个字符，输出最多 2,048 tokens；模型失败或空回复时回退本地抽取摘要。
- RULER 当前 v2 官方流程要求 NeMo-Skills 与 vLLM、SGLang 或 TensorRT-LLM 等自托管服务；不能在当前 Mac 上照官方流程运行。
- LongMemEval-V2 支持 OpenAI-compatible reader endpoint 和题目抽样，但官方方法列表不包含的卢；评判 endpoint 也需要单独核对。
- ContextBench 的 gold-context evaluator 能评估 agent 轨迹，但必须先有兼容轨迹文件；当前没有的卢轨迹适配器。

## 资料

- [NVIDIA RULER](https://github.com/NVIDIA/RULER) 与 [RULER v2 NeMo-Skills 流程](https://github.com/NVIDIA/RULER/tree/rulerv2-ns)
- [LongMemEval-V2](https://github.com/xiaowu0162/LongMemEval-V2)
- [EuniAI ContextBench](https://github.com/EuniAI/ContextBench)
- [DeepSeek 官方模型与价格](https://api-docs.deepseek.com/quick_start/pricing)
- [的卢压缩流水线 ADR-0007](../adr/0007-context-compression-pipeline.md)
- [LongMemEval/ContextBench/RULER 评测现状](./2026-12-22-m0-first-baseline.md)
