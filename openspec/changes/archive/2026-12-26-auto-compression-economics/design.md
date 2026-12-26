# Design: auto-compression-economics

## Context

五层管道骨架（ADR-0007）已落地：L1 溢出落盘 / L2 脚手架清理 / L4 折叠覆盖层（配对吸附 `snap_range_to_tool_turns`、应用校验 `apply_summary_overlays`、类型化错误不落盘）/ L5 兜底摘要（执行器可插拔 + 本地回退 + 3 次熔断）均有 spec 与实现。自动压缩路径 `compress_view_if_over_limit`（crates/dilu-core/src/agent.rs:753-820）当前逻辑：估算超显式阈值 → 对齐工具轮 → `journal.append_summary_overlay`。首轮基准（2026-12-25）显示 60k 翻页场景 18 次折叠、约 19 万输入 token，总成本反超无损路线——触发与粒度无经济学约束是根因。

同批修的缺陷（已证实）：`compress_view_if_over_limit` 以视图下标（覆盖层应用后的序列）去索引 `snapshot.message_ids`（全量序列）取端点 id（agent.rs:786-787）。已有覆盖层生效时两套坐标错位：轻则 `InvalidOverlay` 拒绝（自动压缩静默失效），重则覆盖错误区间。基准「两档 400」的根因即此类。

## Goals / Non-Goals

Goals：
- 折叠决策有经济学：净收益 > 0 才折，防碎片化折叠反噬。
- 折叠账目可观测（status 工具），为闸门参数调优提供数据。
- 摘要质量下限：保留清单 + 嵌套摘要要点并入，防折叠丢关键事实。
- 溢出/折叠原文可检索，找回路径从「知道路径」放宽到「记得关键词」。
- 修复端点坐标错位缺陷，补先红后绿回归测试。
- 请求体键序确定性显式化（workspace 显式声明，摆脱传递特性统一）。

Non-Goals：
- 不做 message 级逐条压缩、中间代理拦截、KV 层压缩、ctx_ 路由插件形态、每轮实时去重（proposal Non-goals 同）。
- 不改显式阈值路径既有语义；不动熔断语义；不改会话存储格式（账本与索引都是会话内派生物）。
- 不引入新外部依赖：FTS 索引用已有依赖栈内的能力评估，若无合适组件则降级为内存倒排（设计决策见 Decisions D3）。

## Decisions

**D1 闸门放 agent.rs 还是 compression.rs → 放 compression.rs 纯函数 + agent.rs 薄挂载。**
闸门判定 = 纯函数（输入：估算序列、配置、既有账目；输出：FoldDecision{Fold / Defer{reason}}），落在 compression.rs 与既有 snap/apply 并列，单测不需要 journal 桩。agent.rs 只在 `compress_view_if_over_limit` 入口调判定、按 Defer 原样返回。备选：把判定内联在 agent.rs——被否，agent.rs 刚从 1343 行拆到约 1010 行，不再往回塞。

**D2 坐标系缺陷修法 → `compress_view_if_over_limit` 的端点 id 改从视图序列自身取。**
`view`（应用覆盖层后的 `Vec<Message>`）与「产生它的视图序列」一一对应；把端点 id 解析改为对视图序列按 id position 解析（与 `apply_summary_overlays` 内部端点解析同法）。新覆盖层的 start/end 必须引用视图序列中实际存在的 id，`apply_summary_overlays` 的既有校验自然通过。同时收紧 `snap_range_to_tool_turns` 调用前的区间来源注释。回归测试先红：构造「一次覆盖层生效 + 二次触发压缩」的会话，断言二次落盘成功且端点 id 存在（当前实现返回 Session/InvalidOverlay 错误或错位端点）。

**D3 检索索引形态 → 先内存倒排，不引 SQLite。**
FTS5 要引入 rusqlite（新增 C 依赖 + deny.toml 白名单 + 供应链评审），而本 change 的检索需求是「关键词定位条目」不是「BM25 排序质量」。首版：会话内 `BTreeMap<entry_id, 倒排>`，分词按空白+标点切、小写归一，足够覆盖「记得关键词」场景；接口留 `SearchIndex` trait，后续要 BM25 再换实现（扩展缝）。spec 只约束行为（可检索、回退线性、返回结构一致），不绑实现，符合 spec 纪律。

**D4 账本位置 → 内存 + status 输出，不落盘。**
账本是调优观测数据不是事实数据（事实在 journal），落盘反而制造格式迁移面（宪法 Article 4）。`ContextControlState` 加 ledger 字段，`ContextStatusTool` 输出。净收益判定需要的「后续请求节省」用估算口径：折叠覆盖量 × 后续请求次数近似，status 里标注口径（诚实纪律，数字注口径）。

**D5 保留清单执行方式 → 提示词协议 + 校验双保险。**
摘要执行器输入模板追加保留清单指令与旧覆盖层文本；输出侧用确定性校验（被折叠范围内的路径/错误原文子串命中检查）不合格即视为本次摘要失败，走既有回退链（provider→local→熔断）。不引入结构化摘要格式（兼容四 provider 的纯文本通道）。

**D6 serde_json preserve_order → workspace 根 Cargo.toml 显式 `serde_json = { version = "1.0.157", features = ["preserve_order"] }`。**
当前该特性经 tree-sitter build-dep 特性统一「碰巧」启用；显式声明后依赖图变动不再翻转键序。零运行时改动。

**D7 闸门参数从哪来 → `RuntimeConfig` 新增 `compression` 配置组（env：`DILU_COMPRESSION_EFFECTIVE_WINDOW_RATIO` / `DILU_COMPRESSION_MIN_FOLD_TOKENS` / `DILU_COMPRESSION_PROTECT_RECENT_TURNS`），缺省 0.6 / 50000 / 2，非法值拒绝启动（与 DILU_SUMMARY_EXECUTOR 同纪律）。经既有 with_* builder 注入 AgentLoop。**

## Risks / Trade-offs

- [闸门过严导致该折不折、上下文逼近真窗口] → 有效窗口 0.6 留 40% 余量；Defer 挂起后每次触发点重估；status 账本暴露「挂起次数」便于调参；极端情况下 L5 兜底全量摘要仍在（spec 既有需求不撤）。
- [净收益估算口径粗（请求次数未知）] → 用保守下界估算（当前会话请求数外推），宁可少折不少折；估算公式进 design 注释，账本记录实际值供校准。
- [保留清单校验误判（路径在摘要里换了写法）] → 校验只查子串命中不查格式；失败走回退链不阻断；local 执行器天然逐字保片段，校验对 local 恒过。
- [内存索引大会话内存占用] → 只索引溢出预览关联的原文与折叠原文，单条上限沿用 L1 的 50k 字符口径；超限索引条目降级为仅存路径关键词。
- [嵌套摘要信息稀释] → 旧覆盖层文本强制进新摘要输入 + 要点并入校验；分层稀释是 DCP 已知权衡，本设计以「保留清单逐字项」兜底关键事实。

## Migration Plan

单仓库内增量落地，无数据迁移：新配置缺省值即新行为（有效窗口缺省启用，显式阈值路径并存）；账本与索引均为会话内派生物，旧会话打开行为不变（宪法 Article 4 无涉）。回滚 = 还原配置（显式阈值-only）或还原提交；无存储格式变更需要回移。

## Open Questions

（无——参数缺省值、索引形态、账本口径均已定，调优在基准回归里做，不改 spec。）
