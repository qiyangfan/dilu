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
      归一化；流式 TTFT/TPS 留待流式接口任务，不在 M0 判据内——见 HANDOFF 待确认项；
      2026-12-29 explicit-provider-selection 归档：运行时必须显式设置 `DILU_PROVIDER`，缺失即报错；
      2026-12-31 add-full-provider-support 进行中：供应商/协议解耦为字符串供应商与显式协议，补全 22 个供应商预设、
      云选项校验、Bedrock Converse + SigV4，并有意将自定义端点边界由“仅本机回环”调整为“远程 HTTPS 或回环 HTTP”
      （ADR-0032，部分取代 ADR-0031 的固定枚举与仅回环条款））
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
- [x] 自动压缩经济闸门：有效窗口触发线 + min_fold/净收益双门槛 + 回水死区 + 折叠账本
      （2026-12-26：auto-compression-economics change 归档；60k 档基准总成本省 12.1%、
      耗时 -61%，基准数据见 docs/benchmarks/2026-12-25-lossless-vs-compress-first-round.md）
- [x] 模型自管理上下文四工具（compress / decompress / search_context / status）：
      前沿档默认、其余档 opt-in；子会话继承父压缩上下文（检索式；ADR-0007 第 8 条）
      （2026-12-22：四工具落地并默认开、DILU_CONTEXT_TOOLS=off 关闭；AgentLoop 快照重灌 +
      overlay 差量对账写回 journal；子会话继承与前沿档分档未见实现——见 HANDOFF 待确认）
- [x] 权限三档（先应用层；OS 沙箱留给 M2）
      （2026-12-22：ReadOnly/WorkspaceWrite/CommandExecution + ApplicationAuthorizer + 测试先行红绿记录）
- [x] TUI 可交互
      （2026-12-22：多轮对话 + 会话持久化 + 3 列极窄终端回归修复 + 静默模式测试钩子；
      2026-12-29 tui-shortcuts-and-layout 归档：Ctrl+C 两段式退出、Esc/Ctrl+I 打断、
      Ctrl+D 空输入退出、待审批打断先拒绝、用量面板 Esc 关闭，两行底栏与界面重绘）
      （2026-12-29 tui-ux-refresh 归档：角色与状态语义样式、内容优先布局、紧凑终端优先保留审批区与输入）
      （2026-12-30 slash-command-discovery 归档：命令提示与会话动作、MCP 单服务器管理、技能安装与单次调用；语言和状态栏密度由启动配置选择）
- [x] 用量观测与费用估算：TUI 底栏与 `Ctrl+O` 明细、JSONL/trace/审计用量摘要、
      上下文窗口口径与请求平均速率、provider 回报或本地估算费用（2026-12-29：
      usage-observability 与 usage-cost-estimation 归档；token 只取 provider 回报，
      缺失显示未知不补零；费用带条件、来源与核验日期，条件不足保持未知）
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

- [x] MCP 支持（rmcp 薄封装，ADR-0006；stdio 传输 + 工具注册已由 mcp-client change
      交付；OAuth/HTTP 传输属 M2 服务器治理范围，非本条缺口）
- [x] 技能开放标准兼容（`.agents/skills` + SKILL.md；skills-compat change 交付，
      评审 P1/P2 已修：闭合围栏校验、文档口径）
- [x] AGENTS.md 项目指令（逐目录发现）+ `.claude` 只读兼容 opt-in（ADR-0003；
      project-instructions change 交付，评审 P1/P2 已修）
- [x] 子代理（委托深度封顶、权限只减不增、预算熔断；subagent-delegate change 交付，
      评审 P1 深度传播已修 + 真实链路回归测试）
- [x] 子代理后台化 + 后台任务完成回调：完成事件暂存 delegate 工具事件槽
      （`take_completed_events`），宿主取走后下回合注入主对话，硬打断不波及后台
      子代理（ADR-0018 最小形态；统一事件总线不在本条范围，M3 候选）
- [x] 内置子代理角色（research/review/implement profile）：角色元数据表驱动
      工具面/后台策略/提示词，审批缝与预算随链继承（后台路径同口径，评审
      P0 审批旁路已修）；提示词目录覆盖 + 空文件类型化拒绝（built-in-subagent-roles
      change 交付）
- [x] 长期记忆最小形态：MEMORY.md 索引 + 主题文件 + 会话启动注入索引 + 模型自编辑
      （ADR-0008 二修：原 M3 提前；distill 自动沉淀闭环不排 M0–M2；
      memory-files change 交付，评审 P1 保留路径拦截已修 + P2 原子写已修）
- [x] hooks（生命周期）+ 哈希信任闸：统一事件总线的进程外订阅者（ADR-0016），
      扩展只收紧不放宽——deny 立即生效，allow 仅为降噪建议且需审批策略显式授权
      （lifecycle-hooks change 交付：事件总线 + veto 通道 deny、argv 配置 +
      SHA-256 lock 信任闸 fail closed、ReadOnly 档不执行、10 秒硬超时；
      评审 BLOCK 两条已修：spec 拒启语义对齐、观测通道补挂）
- [x] trace 订阅者插件：工具 / provider / MCP 调用 span 落本地 JSONL，事件 schema 带
      耗时 / 重试 / 计量字段；span 引用会话树中的任务级 input / output（不复制 payload），
      默认不上屏；OTLP 远端导出 opt-in（ADR-0016）
      （2026-12-23：trace-subscriber change 交付——SessionStart/PreToolUse/PostToolUse
      span 落 .dilu/trace-<pid>.jsonl，digest 摘要非原文，默认关闭零行为，写入期 fail-open；
      OTLP 仅留配置缝值域锁死 "none"；provider/MCP span emit 点随 M2 审计流补；
      评审 P1（pre span 生产路径未 emit）已修 + 真实链路集成测试）
- [x] 会话分叉 / 导出（session-fork-export change 交付；fork 落 branch 标记、
      重开按末记录祖先链还原、导出纯读无凭据；评审 BLOCK→返工→复评 MERGE，
      契约文字已同步）
- [x] 合适时机插入：排队消息在自然边界（工具调用 / 回合边界，兼顾缓存经济性）注入
      主对话（ADR-0017；2026-12-23：prompt-injection-points change 交付——工具边界
      drain-all FIFO 注入、打断不消费、TUI 双队列对账去重；评审 BLOCK→返工→复评 MERGE）
- [x] btw 旁路提问：独立上下文的兄弟分支，结果可选择带回主对话（ADR-0017）
- [x] 对话级回溯：树内分支切换，原分支保留（文件成对回滚见 M2；ADR-0017；
      2026-12-23：conversation-rewind change 交付——Ctrl+R 单步回退、branch 标记重开还原、
      busy 拦截；评审通过有备注 P2/P3 已处理）
- [x] 消息撤回与编辑：新分支语义（原文永存、活跃 turn 先打断、编辑权在用户、
      文件副作用不自动回滚）（ADR-0017；2026-12-23：message-retract-edit change 交付——
      Ctrl+U 撤回 / Ctrl+W 编辑、UI 线程 busy 先打断、动作严格回合间执行；评审 OK with notes）
- [x] 三平台发行 + 自升级
      （2026-12-23：release-selfupdate change 交付——release.yml 三原生 runner
      SHA 钉版出 `dilu-<版本>-<三元组>` 产物 + sha256 两列校验和上传 GitHub Release；
      `dilu update` 域锁定（api.github.com + releases/download 前缀）→ 128MiB 限读 →
      SHA-256 校验 → 原子替换（临时→权限继承→.bak→就位，失败回滚并提示 .bak 位置）；
      `dilu version`/`--version` 不启 TUI；校验不匹配负向验收红一次实录（原字节不变）；
      评审 P1 执行位丢失已修 + 权限位回归测试；F6 慢网 120s 超时记须知项。
      真实三平台产物下载与自升级实装验证待 CI tag 推送，属发布动作留 owner 逐次授权；
      本机交叉编译受 C 依赖（rquickjs/tree-sitter）限制不可行，已记 design D2）
- [x] 符号导航工具：definition / references（tree-sitter 符号索引 + 纯 Rust 遍历候选；
      ADR-0014；2026-12-23：symbol-navigation change 交付——同名口径 AST 查询、
      skipped/truncated/candidates 透明降级、200 条上限；评审 P1/P2 返工后归档）
- [x] LSP 适配器缝：opt-in 默认关闭、独立进程、硬超时 5s、崩溃自动降级 AST 层
      （ADR-0014；2026-12-23：lsp-bridge change 交付——DILU_LSP_SERVER 单变量 opt-in、
      source 标注透明、无僵尸回收、环境减法不透传密钥；评审 P2 子代理继承返工后归档。
      首个语言服务器真机试点（rust-analyzer 锚点语义 / path URI 编码）仍待真机验证，
      随后续行号增强任务核销）
- [x] code mode 批量调用沙箱：QuickJS（rquickjs）+ tool_search 渐进披露；沙箱内工具调用
      走同一审批引擎（ADR-0015；不入 12 条底线闸门，单独验收）
      （2026-12-23：code-mode change 交付——最小内建 QuickJS 沙箱 + call_tool 门面
      同一授权引擎 + 四限熔断（interrupt handler + 门面 deadline 合成完整墙钟）；
      阈值 12 触发工具面收窄为 tool_catalog/tool_search/code_mode 三定义，遮蔽而非删；
      DILU_CODE_MODE 默认 on；评审 P1 生产 attach 缺失返工后归档）
- [x] 工具文档自动生成强校验门禁：生成器真启动每个插件读定义，漂移即红（dsh 思路；ADR-0016）
      （2026-12-23：plugin-docs change 交付——dilu tool-docs generate/check 双命令，
      注册表与默认工具面同源且剥离面开关/凭据（CI 可跑）；GATES #9 登记，ci.yml gate 接线；
      漂移注入红一次（报 drifted for 'background_status'）后归档）
- [x] plugin_manager 基础：模型可用的本地插件列出 / 启用 / 停用（热启停：遮蔽而非删除），
      授权缓存随卸载失效，加载过哈希信任闸
      （外部插件安装延后 M3；ADR-0016）
      （2026-12-23：plugin-manager change 交付——PluginRegistry 停用遮蔽集（全读取路径过滤，
      列表保留 enabled=false 条目）、锁中毒 fail closed（读视为停用、写报 StatePoisoned）、
      ToolAction::ManagePlugins 按执行类审批（只读/写档拒绝）、错误文案经 json! 转义；
      授权缓存失效随 M2 授权缓存落地起测，哈希信任闸随 M3 外部插件安装落地）

**退出判据**：立项报告 §三 的 12 条底线清单逐条核对全勾；
老 Claude Code 项目文件零改动可用；三平台产物实装可用；
ADR-0014 验收：符号导航在样例仓库 definition 命中可用，杀掉 LSP 进程后编辑仍成功（降级路径红一次）；
ADR-0015 验收：code mode 沙箱逃逸负向用例红一次（JS 无文件/网络直达），并按判尺 1 跑开/关对照；
ADR-0016 验收：工具文档门禁在注入漂移时红一次；热启停验收：停用插件后模型工具面即时遮蔽（授权缓存失效约束随 M2 授权缓存落地起测）。

## M2 — 差异化三支柱立住（安全专项）

- [ ] OS 沙箱三平台（ADR-0005：搬 anthropics/sandbox-runtime + 参考 codex-rs；
      macOS Seatbelt 动态 SBPL；Linux 默认 Landlock + seccomp；Windows 受限令牌简版并明示弱点）
      （macOS/Linux 已实现；Linux 裸机真机复验全绿——Ubuntu 26.04.1 + kernel 7.0.0-48，
      userns 放开后 16 测试全真跑；ADR-0020 Linux namespace egress。Windows 当前没有 OS
      沙箱启动器，现行规格只写应用层权限，与 ADR-0005 的受限令牌决策冲突；M2 闸门未通过）
- [x] 进程级网络出口代理：默认拒绝、按域名放行、放行后才解析 DNS、不依赖环境变量
      （2026-12-23 egress-proxy change 归档 2026-12-23-egress-proxy；Linux 侧 ADR-0020 namespace+relay）
- [x] hooks / 配置哈希信任（2026-12-23 project-trust change 归档
      2026-12-23-project-trust；hooks.lock 基线 + fail closed + 显式重信任；
      2026-12-30 起项目指令与技能不进入内容哈希信任闸，见 ADR-0029）
- [x] 审计决策事件流：记决策而非调用；本地 JSONL 记录后台任务生命周期事件，
      审计与 trace 语义分开（ADR-0016/0018）
      （2026-12-23 audit-event-stream change 归档；现行审计规格把导出锁定为 `none`，
      没有 OTLP 或远程写入路径；不得将其描述成 SIEM 远程留存）
- [x] 密钥路径默认减法：环境变量减法 + 凭据文件默认拒读（2026-12-23-secret-path-hygiene；凭据名单拒读 + hooks 环境白名单单源 + MCP/bash 减法回归钉）
- [x] 三级审批 + 授权缓存；AI 代审；裁判模型（2026-12-24-approval-engine 归档：
      DILU_APPROVAL_MODE off/ai_review/always_ask 默认 off；fail closed；
      审计来源 approval_cache/user_prompt/approval_interceptor；TUI y/n/Esc、方向键/Enter 与鼠标选择；
      2026-12-29 approval-prompt-selection 归档：忙时 Esc/Ctrl+I 先拒绝审批再中断；
      独立评审两处 P1 返工后复审 PASS；specs/approval-cache +5）
- [x] 配置热加载（L1 数据文件改动即时生效，ADR-0016 热插拔语义）（2026-12-24-config-hot-reload
      归档：approvals.json 共享代 mtime 检查，外部编辑/损坏/删除同会话即时生效，
      记账不误重读；删除按 corrupted 口径 fail closed；reloaded 审计；
      独立评审 P1 契约偏差返工后通过；specs/approval-cache +1）
- [x] 回收站删除：delete_file/restore_file 原子移动 + 按 id 恢复，拒绝覆盖；
      守卫链（凭据/保留记忆/.dilu 自身/目录/符号链接）大小写不敏感
      （2026-12-24-recycle-bin-delete 归档：specs/file-recycle-bin +1，
      独立评审 BLOCK P1 大小写绕过返工后通过，竞态窄窗口已备案）
- [x] 会话回溯之文件成对回滚：回溯/撤回/编辑后确认回滚——快照写回 / 新建进
      回收站 / 删除恢复；覆写但快照缺 = 跳过上报；git sha 仅记录不参与恢复
      （评审翻转：提交树恢复会冲掉未提交改动；原「git 优先」案移入 D6 翻转条件）
      （2026-12-24-file-pair-rollback 归档：specs/file-pair-rollback +3，
      独立评审 BLOCK：P1 规格与实现矛盾改口径、P1 覆写无快照误判修复、
      P2 回滚动作接审计账面，全项返工后通过）
- [x] 成对回滚加固：逐触达独立快照（anchor ID + touch index，独占创建）、
      回滚逆序撤销、快照/目标 I/O 收敛工作区内、旧锚点无存在证据则跳过
      （2026-12-24-harden-file-pair-rollback 归档：specs/file-pair-rollback
      MODIFIED 2 + ADDED 2；runtime::tests 49 过、workspace 452 过、
      clippy -D warnings、strict 过）
- [x] 「默认不可读全盘」读权限差异化（单列工期，不并入沙箱任务点）
      （2026-12-24-read-zones 归档：specs/read-zones +3；默认拒 `.dilu/**` ∪
      凭据清单、`read-policy.json` 追加并集、损坏全拒、伪装路径归一化
      （评审 P0-1 修复）；audit 复用 authorization_decision source=read_policy；
      独立评审 P0/P1 全部返工后通过）
- [x] 每月安全响应带宽固定预留（2026-12-24 起，ADR-0021：每月 2 个工作日，
      可结转一个月、不可挪用；事件驱动不受额度限制；使用情况记 HANDOFF 验收记录；
      .github/SECURITY.md 已向报告者披露）
- [x] 审批缓存加固：`.dilu` 状态目录/`approvals.json` 逐级 symlink 判定，
      越界读写 fail closed（读按损坏、persist 拒绝且外部字节不变）；
      缓存文件 1 MiB 限长读，超限按损坏不整份读入内存
      （2026-12-24-harden-approval-cache 归档：specs/approval-cache +2，
      approval_engine 26 过、workspace 452 过、clippy -D warnings、strict 过）
- [x] 审批缓存持久化原子写与锁内记账：persist 改同目录临时文件+rename
      原子替换，中断不留截断缓存；共享代 note_approval 锁内 push 单条，
      并发批准不丢条目；跨进程竞态记已知边界（guard-approval-integrity，
      ADR-0024：specs/approval-cache +2 scenario、workspace 454 过、
      clippy -D warnings、strict 35/35 过）
- [x] 压缩执行器可插拔（本地摘要器 / 主 provider + 失败回退本地，
      2026-12-24-summary-executor-pluggable 归档：specs/context-compression ~1；
      LocalSummaryExecutor 确定性抽取 + ProviderSummaryExecutor（provider 失败/
      空回退回退本地）+ DILU_SUMMARY_EXECUTOR 缺省 provider / 非法报错；
      评审 P1 两项返工后通过）；长上下文基准三件套
      （RULER / LongMemEval / ContextBench）+ 无损 vs 有损对照
      （判尺 3；ADR-0007）—— 基准三件套待真实 API 凭据，标待确认
      （headless-runner 已交付 dilu run 无交互入口，评测 runner 可直驱）
- [x] 上下文守护层：硬窗口前的确定性移出（ADR-0025，
      2026-12-27-context-guard-tier 归档：specs/context-compression +2 MODIFIED 1；
      摘要路优先、熔断/无执行器/闸门挂起后补位；移出粒度对齐完整工具轮次；
      DILU_GUARD_TRIGGER_RATIO / DILU_GUARD_TARGET_RATIO 缺省 0.9/0.8 非法拒启；
      无可移时 AgentError::ContextOverflow 显式终止不发请求，
      TUI/headless 均展示估算与触发线；runtime 配置注入断链与错误文本
      被吞两处缺陷评审返工后修复；guard 测试 11 过、dilu 119+7 过、
      clippy -D warnings、strict 35/35、make check 全绿）

**退出判据**：安全 P0 清单逐条核对 + OWASP Agentic Top 10 走查；
三层效率框架第一份公开对比报告；安全模型文档发布（判尺 4）。

**当前状态（2026-12-29）：未通过。** P0 与 OWASP 走查已记录
[`安全模型.md`](安全模型.md)；Windows 沙箱仍缺实现且 ADR/规格口径冲突。
MiniMax M4 试跑因 API 返回 HTTP 401 未产生比较数据；公开对比报告未完成。
安全模型改动目前只在本地工作区，尚未公开发布。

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

## 待触发改进项（全仓评审 2026-12-27 登记）

- MCP 热重启前置：`Tool::name() -> &'static str` 契约迫使 MCP bridge 以
  `Box::leak` 分配工具 id（单次启动有界；plugin-manager 热重启 MCP 服务器时
  会无界累积且 DuplicateId 拒绝重注册）。触发条件：plugin-manager 热重启
  MCP 立项时，将 `Tool::name` 改 `Cow<'static, str>` 或注册表持有 id 所有权。
