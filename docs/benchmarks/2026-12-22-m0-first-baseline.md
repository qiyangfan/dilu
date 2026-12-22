# M0 首组效率基准（2026-12-22）

> 口径按 NORTH-STAR 判尺 1：harness-aware（模型 + harness + 环境一体记分），不开无口径跑分。
> 本次数据仅 M0 基线留档，不构成对外效率对比结论（样本小、单模型、单任务）。

## 任务与判尺

- 任务：修复 `/tmp/dilu-bench-repo/calc.py` 中 `add()` 的 `a - b` 缺陷，要求返回 `a + b`；验证通过标准为 `python3 -c "import calc; assert calc.add(2,3)==5"`。
- 模型：`gemini-3.5-flash-lite`（GEMINI_API_KEY 免费层，含 429/503 限流噪声）。
- 环境：macOS 本机，2026-12-22；每臂每轮重置仓库后运行。
- 成功判据：文件内容修复 + 模型给出最终汇报。本次采样两臂 6/6 全部成功。

## 两臂设计

| 臂 | 形态 | 工具 | 权限 |
|---|---|---|---|
| A（dilu-full） | `AgentLoop` 完整链路 | read_file / edit_file / search_files / bash（4 个注册工具 + 模型侧工具声明） | CommandExecution |
| B（freehand-style） | 手写最小循环（24 轮上限）+ 7 行提示词 | 仅 bash（1 个工具声明） | CommandExecution |

- 两臂共用同一 `GeminiProvider` 适配器与同一 `UsageMeter` 计数装饰器；差异只在 harness 形态（AgentLoop vs 手写循环）与工具面。
- 探针代码在仓库外 `/tmp/dilu-bench/probe`（path 依赖 dilu-core / dilu-providers），不入主库。

## 数据（3 轮采样）

| 臂 | input tokens | output tokens | provider calls | wall (s) |
|---|---|---|---|---|
| A-r1 | 3850 | 192 | 5 | 23.7 |
| A-r2 | 3850 | 194 | 5 | 6.9 |
| A-r3 | 3850 | 193 | 5 | 4.1 |
| **A 中位** | **3850** | **193** | **5** | **6.9** |
| B-r1 | 5519 | 227 | 9 | 14.1 |
| B-r2 | 2500 | 186 | 6 | 11.9 |
| B-r3 | 3995 | 135 | 5 | 5.7 |
| **B 中位** | **3995** | **186** | **6** | **11.9** |

## 读数（限定本次样本）

- A 臂 token 用量完全恒定（3850 in × 3）：AgentLoop 的消息视图、工具声明、系统提示组装确定性可复现；B 臂波动大（2500–5519），提示词短但轮次轨迹不定。
- A 臂 provider 调用次数恒定 5 次（read → edit → read 复核 → 汇报的固定形态）；B 臂 5–9 次不等。
- 本任务上 dilu 完整形态没有多花 token：中位 input 比 FreeHand 还低 3.6%，因为结构化工具声明换来了更短的轨迹。
- wall 时间噪声大（限流重试混入），不作为本次结论依据。

## 已知噪声与限制

- GEMINI_API_KEY 免费层 429/503 间歇限流；采样间隔 35s 下仍偶发（本次 6 轮采样内探针失败重试后全部成功，未计入失败重试耗时）。
- 单任务、单模型、3 轮样本：只用于记录 M0 基线形态，不外推。
- `gemini-3.5-flash-lite` 在 FreeHand 形态下多次出现 `MALFORMED_FUNCTION_CALL`（模型试图调用不存在的工具）；这属于模型-提示词交互噪声，已记录。
