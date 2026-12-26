# Tasks: auto-compression-economics

## 1. 缺陷修复：端点坐标错位（测试先行，宪法 Article 9）

- [x] 1.1 先红：写回归测试——已有覆盖层生效时二次触发自动压缩，断言新覆盖层端点 id 取自视图序列且 `append_summary_overlay` 成功落盘；当前实现下该测试必须失败（`cargo test -p dilu-core compress_view` 观察红）
- [x] 1.2 修复 `crates/dilu-core/src/agent.rs` `compress_view_if_over_limit`（:786-787 附近）：端点 id 解析改从视图序列按 id position 解析，对齐 `apply_summary_overlays` 的端点语义；保持显式阈值路径行为不变
- [x] 1.3 验证：1.1 测试转绿；`cargo test -p dilu-core` 全绿（含既有 `context_limit_snaps_split_tool_turn_before_persisting_overlay` 不回归）

## 2. 经济闸门调度器（compression.rs 纯函数 + agent.rs 挂载，测试先行）

- [x] 2.1 先红：写闸门判定单测——超有效窗口且可折叠量/净收益过线→Fold；低于 min_fold_tokens→Defer；折叠后未超回水位→Defer；显式阈值-only 场景行为不变（`cargo test -p dilu-core fold_gate` 红）
- [x] 2.2 compression.rs 新增 `FoldGateConfig{effective_window_ratio=0.6, min_fold_tokens=50000, protect_recent_turns=2}` 与 `fold_decision(...) -> FoldDecision` 纯函数；估算口径注释写明保守下界公式
- [x] 2.3 `RuntimeConfig` 新增 compression 配置组（env `DILU_COMPRESSION_EFFECTIVE_WINDOW_RATIO` / `DILU_COMPRESSION_MIN_FOLD_TOKENS` / `DILU_COMPRESSION_PROTECT_RECENT_TURNS`，缺省 0.6/50000/2，非法值拒绝启动），经 with_* builder 注入 AgentLoop；`cargo test -p dilu config` 覆盖非法值拒绝
- [x] 2.4 agent.rs `compress_view_if_over_limit` 入口挂闸门：Defer 时原样返回视图不落盘；保护最近 N 轮纳入候选范围回退；验证 2.1 转绿 + 既有自动压缩测试全绿

## 3. 折叠账本与 status 输出

- [x] 3.1 `ContextControlState` 加内存账本字段（fold 事件：成本/覆盖量/累计节省/回本判定/挂起次数，口径标注）；`ContextStatusTool` 输出账目摘要；写单测断言 status 输出含账本且会话结束无残留文件
- [x] 3.2 验证：`cargo test -p dilu-core` 全绿；账本不写会话存储（grep 断言 session_journal 无账本序列化路径）

## 4. 保留清单与嵌套摘要

- [x] 4.1 摘要输入模板追加保留清单指令（路径带行号/签名/错误原文/数值口径/用户目标硬约束逐字保留）与旧覆盖层文本；子代理结果与技能内容标注强制保留；写模板单测
- [x] 4.2 输出侧确定性校验（子串命中检查），不合格按摘要失败走既有 provider→local 回退链；写校验单测（命中/未命中/local 恒过三例）
- [x] 4.3 嵌套折叠：新范围完整包含旧覆盖层时旧摘要文本进输入、要点并入校验；写先红单测（旧要点丢失→校验拒绝）后实现转绿
- [x] 4.4 验证：`cargo test -p dilu-core` 全绿；既有熔断/回退测试不回归

## 5. 本地检索索引（search 索引优先 + 线性兜底）

- [x] 5.1 新增 `SearchIndex` trait + 内存倒排实现（空白+标切词、小写归一，单条上限沿用 50k 口径）；先红单测：溢出落盘条目按关键词可检索、索引删除后从会话记录重建且存储文件无改写
- [x] 5.2 `ContextSearchTool` 索引优先、不可用回退既有线性扫描，两路返回结构一致；写单测（索引命中/回退命中/结构一致三例）
- [x] 5.3 验证：`cargo test -p dilu-core` 全绿；未引入新外部依赖（`cargo tree` 确认无 rusqlite）

## 6. 字节纪律：serde_json 显式 preserve_order

- [x] 6.1 根 `Cargo.toml` 显式声明 `serde_json` features = ["preserve_order"]；`cargo generate-lockfile` 后 `cargo tree -p dilu-providers -e features -i serde_json` 断言特性来自本仓声明
- [x] 6.2 验证：`make check` 相关项（fmt/lint/test/deny）不受影响

## 7. 全量验收

- [x] 7.1 workspace 级 `cargo test --workspace --locked` 全绿、`cargo clippy --workspace --all-targets --locked -- -D warnings` 零告警
- [x] 7.2 `make check` 全绿（完成唯一标准）；60k 基准场景补跑折叠对照，账本数据记录进 docs/benchmarks 附注（数字注口径）

## Workflow follow-up

- 归档流程按 openspec archive 另行执行（评审通过后）
- 提交/推送须用户逐次明确指令
