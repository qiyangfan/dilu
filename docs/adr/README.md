# 的卢 ADR 索引

| 编号 | 决策 | 状态 |
| --- | --- | --- |
| [0001](0001-rust-single-binary.md) | 核心用 Rust，单仓多 crate，发布单二进制 | 已接受（2026-12-22） |
| [0002](0002-license-and-contribution.md) | Apache-2.0 + CLA 先行 + M0–M1 只收 issue | 已接受（2026-12-22） |
| [0003](0003-compat-agents-standard.md) | `.agents` 开放标准一等公民；`.claude` 只读兼容 opt-in | 已接受（2026-12-22） |
| [0004](0004-own-provider-layer.md) | 四协议模型直连层自研 | 已接受（2026-12-22） |
| [0005](0005-sandbox-foundation.md) | 安全 P0 底座搬 sandbox-runtime；Linux namespace / `.git` / 出口见 ADR-0020；Windows 简版 | 部分取代（ADR-0020） |
| [0006](0006-mcp-bet-and-hedges.md) | 押 MCP：rmcp 薄封装 + 版本钉死 + ACP 预留 | 已接受（2026-12-22） |
| [0007](0007-context-compression-pipeline.md) | 上下文压缩五层渐进管道，无损优先 | 已接受（2026-12-22） |
| [0008](0008-memory-flat-files.md) | 记忆走扁平文件，不上向量库/知识图 | 已接受（2026-12-22） |
| [0009](0009-m0-crate-boundaries.md) | M0 workspace 初始 crate 边界 | 已接受（2026-12-22） |
| [0010](0010-provider-http-transport.md) | provider 使用 ureq 作为同步 HTTP 传输层 | 已取代（ADR-0011） |
| [0011](0011-provider-system-tls.md) | provider 使用操作系统 TLS 与证书库 | 已取代（ADR-0012） |
| [0012](0012-provider-ureq-v2.md) | provider 使用 ureq 2 与系统 TLS | 已接受（2026-12-22） |
| [0013](0013-tool-filesystem-capabilities.md) | 文件工具用目录能力约束路径、用 SHA-256 校验编辑锚点 | 已接受（2026-12-22） |
| [0014](0014-editing-navigation-stack.md) | 编辑与导航三层栈：锚点 / AST / LSP opt-in 增强 | 已接受（2026-12-22） |
| [0015](0015-code-mode-sandbox.md) | code mode 批量调用沙箱提前到 M1：QuickJS + tool_search | 已接受（2026-12-22） |
| [0016](0016-extension-ladder.md) | native 级万物皆插件：统一插件内核 + 扩展阶梯（内核/能力两分） | 已接受（2026-12-22） |
| [0017](0017-steering-and-timetravel.md) | 运行控制面与会话时间旅行：排队/插入/打断/btw/回溯分三批 | 已接受（2026-12-22） |
| [0018](0018-background-tasks.md) | 后台任务域：bash/子代理后台运行、打断隔离、完成回调走事件总线 | 已接受（2026-12-22） |
| [0019](0019-search-layering.md) | 搜索分层：引擎搬运（ripgrep）、形化层自研、结构搜索走符号索引 | 已接受（2026-12-22） |
| [0020](0020-linux-namespace-egress.md) | Linux 沙箱用用户命名空间与代理桥隔离网络和 Git 元数据 | 已接受（2026-12-23） |
| [0021](0021-monthly-security-response-budget.md) | 每月固定预留 2 个工作日安全响应带宽，可结转不可挪用 | 已接受（2026-12-24） |
| [0022](0022-file-rollback-no-git-restore.md) | 文件回滚只用快照/回收站，git sha 仅记录不执行恢复写操作 | 已接受（2026-12-24） |
| [0023](0023-m3-scope-draft.md) | M3 范围圈定（插件生态/多代理编排/发布放大三类，触发前不实现） | 草案（2026-12-24，待触发确认） |
| [0024](0024-approval-cache-atomic-persist.md) | 审批缓存持久化原子写（临时文件+rename）与锁内记账，跨进程竞态记为已知边界 | 已接受（2026-12-24） |
| [0025](0025-context-guard-tier.md) | 上下文守护层：硬窗口前的确定性轮次移出，无可移时显式报错终止 | 已接受（2026-12-27） |
| [0026](0026-provider-ureq3-native-tls.md) | provider 使用 ureq 3.6.0 与 native-tls-no-default 系统证书校验 | 已接受（2026-12-27，补记 98dcb20 已落地翻转） |
| [0027](0027-plugin-permission-metadata.md) | 插件权限声明面降级为声明性元数据，授权锚定动作面 | 已接受（2026-12-27，推翻 ADR-0016 决策 4 接线方向） |
| [0028](0028-user-question-channel-unattended-policy.md) | 问答面与审批授权面分离、无人值守不代答、交互提问默认无限等待 | 已接受（2026-12-29） |
| [0029](0029-project-context-excluded-from-trust.md) | 项目指令与技能不进入内容哈希信任闸；hooks 保留独立哈希信任 | 已接受（2026-12-30） |
| [0030](0030-image-input.md) | 图片输入走直接附件：内联会话版本 2、显式模型能力、四协议内容块、后台剪贴板读取 | 已接受（2026-12-30） |
| [0031](0031-json-config-vendor-protocol.md) | 运行配置改为 JSON 文件，拆开供应商与协议，移除普通 DILU_* 配置环境变量 | 已接受（2026-12-30） |
| [0032](0032-full-provider-support.md) | 供应商字符串身份、多协议预设、显式远程 HTTPS 端点与 Bedrock Converse/SigV4 | 已接受（2026-12-31，部分取代 ADR-0031 固定枚举与仅回环条款） |

约定：

- 只增不删；被取代的决策标 `Superseded by ADR-xxxx`，保留原文。
- 每条 ADR 写清被否决的备选与翻转触发条件；没有翻转条件的决策视为偏好，不入 ADR。
- 论证依据在立项报告与三份技术附录的，ADR 引用章节，不复制论证。
- 本目录只收单仓决策；跨仓决策在 longzhong 聚合层 `docs/adr/`。
