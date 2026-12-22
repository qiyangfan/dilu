# 的卢路线图（ROADMAP）

> 只设闸门不设日期；「约 X 周」是单人业余口径的排期参考，不是承诺。
> 纪律：上一闸门判据全过才开下一阶段；openspec change 只表达正在干的下一步，
> 不预写远期 spec 骨架（过期 spec 比没有 spec 危险）。排序以本文为唯一队列，
> change 归档后回写勾稽。判尺见 [NORTH-STAR.md](NORTH-STAR.md)。

## M0 — 可用的核心

- [x] crate 划分 ADR（以立项报告 §七布局为基础就地裁剪，不一次铺满九个 crate；见 ADR-0009）
- [x] 四协议直连层：Anthropic Messages / OpenAI Chat Completions / OpenAI Responses / Gemini；本地端点；
      计量字段归一化（缓存读/写 token、TTFT/流式时长 → TPS，ADR-0004）
      （2026-12-22：四 provider + OpenAiCompatible 本地端点（loopback 校验）落地；计量字段 TokenUsage
      归一化；流式 TTFT/TPS 留待流式接口任务，不在 M0 判据内——见 HANDOFF 待确认项）
- [x] 工具五件套：读、写、哈希锚点编辑、bash、搜索（文件 + 网页；文件搜索 =
      ripgrep 内嵌 + agent 形化层，ADR-0019）
      （2026-12-22：read/write/edit（SHA-256 行锚点）/bash/search 落地；文件搜索为目录遍历形化层，
      ripgrep 内嵌与网页搜索真端点（429 配额）待确认——见 HANDOFF）
- [x] 编辑路径 AST 语法校验：tree-sitter 进程内解析，坏语法即时报错（ADR-0014）
      （2026-12-22：SyntaxValidator + 四 grammar（Rust/Python/JS/TS）精确锁版；write_file/edit_file
      写盘前全文校验，ERROR/MISSING 拒写保原文；无 grammar 语言放行——降级纪律）
- [x] 树形会话存储：JSONL + 父指针，append-only，原始记录永不删——覆盖面含子代理
      完整轨迹与 MCP 往返 payload（折叠只是 overlay，原文永存；ADR-0007/0016）
      （2026-12-22：dilu-session JSONL + parent_id + 环检测 + 写失败毒化防护 + close/reopen 原字节保留测试）
- [x] 基础压缩：五层管道前两层 + 兜底摘要（ADR-0007）
      （2026-12-22：SummaryOverlay 源区间校验 + SummaryExecutor + SummaryFallback 三次熔断；
      AgentLoop 视图超限自动压缩并持久化 overlay；端到端测试 runtime::compression_end_to_end）
- [x] 模型自管理上下文四工具（compress / decompress / search_context / status）：
      前沿档默认、其余档 opt-in；子会话继承父压缩上下文（检索式；ADR-0007 第 8 条）
      （2026-12-22：四工具落地并默认开、DILU_CONTEXT_TOOLS=off 关闭；AgentLoop 快照重灌 +
      overlay 差量对账写回 journal；子会话继承与前沿档分档未见实现——见 HANDOFF 待确认）
- [x] 权限三档（先应用层；OS 沙箱留给 M2）
      （2026-12-22：ReadOnly/WorkspaceWrite/CommandExecution + ApplicationAuthorizer + 测试先行红绿记录）
- [x] TUI 可交互
      （2026-12-22：多轮对话 + 会话持久化 + 3 列极窄终端回归修复 + 静默模式测试钩子）
- [x] 运行控制面最简形态：硬打断 + 消息排队（TUI 可交互的必要组成；ADR-0017）
      （2026-12-22：Ctrl+I 硬打断走 InterruptFlag 轮询、边界收尾入会话；忙时提交入队
      按序投递；steering-minimal change，131 workspace 测试全绿）
- [x] bash 后台化最小形态：超时自动转后台（不杀进程）+ 后台任务状态查询（ADR-0018）
- [x] 压缩 / 文件工具端到端测试集建立（ZCode 教训：最容易坏又不显眼）
      （2026-12-22：runtime compression_end_to_end / summary_overlays_append / 真实仓库无头端到端
      examples/headless_e2e + docs/benchmarks 口径记录）

**退出判据**：在真实仓库完成端到端编程任务；对照 FreeHand 方法论跑第一组效率基准
（判尺 1）并记录口径；`make check` 全绿，测试先行域红绿记录齐全。

## M1 — 行业底线配置 12 条补齐

- [ ] MCP 支持（含 OAuth；rmcp 薄封装，ADR-0006）
- [ ] 技能开放标准兼容（`.agents/skills` + SKILL.md）
- [ ] AGENTS.md 项目指令（逐目录发现）+ `.claude` 只读兼容 opt-in（ADR-0003）
- [ ] 子代理（委托深度封顶、权限只减不增、预算熔断）
- [ ] 子代理后台化 + 后台任务完成回调：BackgroundTaskCompleted 事件经统一事件总线
      排队 + 时机插入通知主对话，硬打断不波及后台任务（ADR-0018）
- [ ] 长期记忆最小形态：MEMORY.md 索引 + 主题文件 + 会话启动注入索引 + 模型自编辑
      （ADR-0008 二修：原 M3 提前；distill 自动沉淀闭环不排 M0–M2）
- [ ] hooks（生命周期）+ 哈希信任闸：统一事件总线的进程外订阅者（ADR-0016），
      扩展只收紧不放宽——deny 立即生效，allow 仅为降噪建议且需审批策略显式授权
- [ ] trace 订阅者插件：工具 / provider / MCP 调用 span 落本地 JSONL，事件 schema 带
      耗时 / 重试 / 计量字段；span 引用会话树中的任务级 input / output（不复制 payload），
      默认不上屏；OTLP 远端导出 opt-in（ADR-0016）
- [ ] 会话分叉 / 导出
- [ ] 合适时机插入：排队消息在自然边界（工具调用 / 回合边界，兼顾缓存经济性）注入
      主对话（ADR-0017）
- [ ] btw 旁路提问：独立上下文的兄弟分支，结果可选择带回主对话（ADR-0017）
- [ ] 对话级回溯：树内分支切换，原分支保留（文件成对回滚见 M2；ADR-0017）
- [ ] 消息撤回与编辑：新分支语义（原文永存、活跃 turn 先打断、编辑权在用户、
      文件副作用不自动回滚）（ADR-0017）
- [ ] 三平台发行 + 自升级
- [ ] 符号导航工具：definition / references（tree-sitter 符号索引 + ripgrep 兜底；ADR-0014）
- [ ] LSP 适配器缝 + 首个语言服务器试点：opt-in 默认关闭、独立进程、硬超时、
      崩溃自动降级 AST 层（首选 rust-analyzer；ADR-0014；不入 12 条底线闸门，单独验收）
- [ ] code mode 批量调用沙箱：QuickJS（rquickjs）+ tool_search 渐进披露；沙箱内工具调用
      走同一审批引擎（ADR-0015；不入 12 条底线闸门，单独验收）
- [ ] 工具文档自动生成强校验门禁：生成器真启动每个插件读定义，漂移即红（dsh 思路；ADR-0016）
- [ ] plugin_manager 基础：模型可用的本地插件列出 / 启用 / 停用（热启停：遮蔽而非删除），
      授权缓存随卸载失效，加载过哈希信任闸
      （外部插件安装延后 M3；ADR-0016）

**退出判据**：立项报告 §三 的 12 条底线清单逐条核对全勾；
老 Claude Code 项目文件零改动可用；三平台产物实装可用；
ADR-0014 验收：符号导航在样例仓库 definition 命中可用，杀掉 LSP 进程后编辑仍成功（降级路径红一次）；
ADR-0015 验收：code mode 沙箱逃逸负向用例红一次（JS 无文件/网络直达），并按判尺 1 跑开/关对照；
ADR-0016 验收：工具文档门禁在注入漂移时红一次；热启停验收：停用插件后模型工具面即时遮蔽（授权缓存失效约束随 M2 授权缓存落地起测）。

## M2 — 差异化三支柱立住（安全专项）

- [ ] OS 沙箱三平台（ADR-0005：搬 anthropics/sandbox-runtime + 参考 codex-rs；
      macOS Seatbelt 动态 SBPL；Linux 默认 Landlock + seccomp；Windows 受限令牌简版并明示弱点）
- [ ] 进程级网络出口代理：默认拒绝、按域名放行、放行后才解析 DNS、不依赖环境变量
- [ ] hooks / 配置 / 技能哈希信任 + 项目信任闸
- [ ] 审计决策事件流：记决策而非调用，OTLP / JSONL 导出（与 trace 订阅者共享导出通道，
      语义分开：审计=安全口径永远在线，trace=诊断口径可关；含后台任务生命周期事件，
      ADR-0016/0018）
- [ ] 密钥路径默认减法：环境变量减法 + 凭据文件默认拒读
- [ ] 三级审批 + 授权缓存；配置热加载（L1 数据文件改动即时生效，ADR-0016 热插拔语义）；
      AI 代审；裁判模型；回收站删除
      （批量调用沙箱已由 M1 承接，ADR-0015）
- [ ] 会话回溯之文件成对回滚：git 锚点优先，非 git 目录用增量快照 / 回收站兜底，
      回滚走确认（与回收站同批建设；ADR-0017）
- [ ] 「默认不可读全盘」读权限差异化（单列工期，不并入沙箱任务点）
- [ ] 每月安全响应带宽固定预留（开工即建，不是 M2 收尾时）
- [ ] 压缩执行器可插拔（本地摘要器 / Anthropic / OpenAI + 端点抖动回退本地）；
      长上下文基准三件套（RULER / LongMemEval / ContextBench）+ 无损 vs 有损对照
      （判尺 3；ADR-0007）

**退出判据**：安全 P0 清单逐条核对 + OWASP Agentic Top 10 走查；
三层效率框架第一份公开对比报告；安全模型文档发布（判尺 4）。

## M3 — 生态与放大（触发条件制）

**触发条件**：用户增长达到可持续信号（具体阈值届时按真实数据定，不预先拍数字）；
触发后先立 ADR 圈定范围再动工。

候选范围（立项报告 §八）：服务器化 + 协议公开、界面插件（MCP Apps 方向）、
记忆与技能自动沉淀闭环（dream/distill 双流水线，proposal-only，ADR-0008 三修）、
确定性 workflows、跨 harness 互操作、
子代理后台监管面板（omp 形态，ADR-0018 翻转项）。

## 非目标（第一年）

见 [NORTH-STAR.md](NORTH-STAR.md)「明确不做什么」，本文不重复。

## 风险与对策

| 风险 | 等级 | 对策 |
|---|---|---|
| 安全体系（沙箱 + 审批）自研工作量超预期 | 高 | M0/M1 先用应用层权限顶住；底座搬 anthropics/sandbox-runtime + 参考 codex-rs；Windows 降级简版；读权限差异化单列工期；每月安全响应带宽 |
| 四强虹吸生态、差异化被跟进 | 高 | 「中立 + 安全」是立场型差异（厂商跟了就背叛自己的分发绑定）；效率报告持续公开建立口碑 |
| Rust 生态缺口（新协议无人封装） | 中 | MCP 外挂进程顶上；核心不换语言（ADR-0004） |
| 单人产能不足 | 中 | M0 范围严格克制；组件搬运优先于自研；闸门制防半成品开新阶段 |
| 上游模型接口变动频繁 | 中 | 协议层独立 crate + 每协议适配测试；注册表带版本元数据 |
| 社区治理（开源后爆发） | 低 | M0–M1 只收 issue（ADR-0002）；CLA 先行；宪法与贡献政策已预先成文 |
