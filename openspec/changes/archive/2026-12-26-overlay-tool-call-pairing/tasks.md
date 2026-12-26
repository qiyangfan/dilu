# Tasks

## 1. 红测试（先红后绿，宪法 Article 9）

- [x] 1.1 `snap_range_to_tool_turns`：区间起点/终点切在工具轮次中间时吸附到轮次边界（向回/回退两向 + 已对齐区间原样返回 + 全消息 span）
- [x] 1.2 `view_pairs_complete`：完整视图通过；缺 tool 结果、缺出处 call、多条结果缺其一三类缺口返回定位
- [x] 1.3 `apply_summary_overlays`：区间拆轮时吸附后应用，视图无悬空；无法修复的组合返回 `DanglingToolCalls`
- [x] 1.4 agent.rs 自动压缩：候选终点切轮次中间时 overlay 端点为对齐端点，最新工具轮完整留在视图
- [x] 1.5 context_compress：拆轮选区静默对齐（`covered_messages` 回报对齐后数）；对齐冲突回 InvalidInput
- [x] 1.6 旧会话回放：含拆对 overlay 的会话 JSONL 正常打开，视图对齐（无法应用的 overlay 跳过不阻断）
- [x] 1.7 原始记录自身悬空序列（无 overlay 触及）原样透传

## 2. 实现（dilu-core / dilu）

- [x] 2.1 compression.rs：`snap_range_to_tool_turns` + `view_pair_gaps` 纯函数；`SummaryError::DanglingToolCalls` 变体；apply 内集成吸附 + 校验
- [x] 2.2 agent.rs：`compress_view_if_over_limit` 走 apply 内吸附路径，overlay 以对齐端点落盘（摘要输入口径不变）
- [x] 2.3 tools/context.rs：`ContextCompressTool::execute` 选区吸附 + 对齐后回报；`hidden_indexes` 复用吸附语义（D5 口径统一）
- [x] 2.4 session_journal.rs：`replay_records` / `append_summary_overlay` 适配（跳过不可应用 overlay，不产生迁移写）

## 3. 验证与收口

- [x] 3.1 dilu-core / dilu 测试全过 + clippy `-D warnings` 干净
- [x] 3.2 `make check` 全绿（含 spec-check 严格校验本 change）
- [x] 3.3 基准探针补跑 auto_compress 10k/60k 两档（/tmp/dilu-bench/probe），成功回填 docs/benchmarks/2026-12-25-lossless-vs-compress-first-round.md 缺口
- [x] 3.4 评审、归档 change、主 spec 同步
