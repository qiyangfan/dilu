# Tasks

## 0. 基线与调研收口

- [x] 0.1 将主干当前审批/TUI 接线（决策区布局、键鼠路由、硬打断、鼠标捕获和 `TerminalSession` 恢复）同步到工作分支，并核对实现入口；验证分支基线包含这些能力后再按本设计接线

## 1. 问题请求、配置与工具契约

- [x] 1.1 先写结构化请求和结算结果类型的单元测试，再实现题目顺序、选项标识、答案原顺序和来源结构；验证 `answered`、`recommended_timeout`、`cancelled` 三种结果稳定往返，`other` 为 `null` 或原样非空文本，取消结果不含 `answers` 且带声明假设的英文提示
- [x] 1.2 先写请求校验失败测试，再实现 1–4 题、1–8 个选项、题目 1000/标签 200/标识 64/自定义文本 4000 个 Unicode 标量边界、未知字段拒绝、标识去空白非空且同题唯一、不占用保留 `Other`（不区分大小写）、单选/多选推荐集合基数与定时模式完整推荐校验、零选项题仅无限等待允许；验证无效请求在等待前返回带 `code` 的 `invalid_input` 错误，空/空白 `Other` 不作为答案提交
- [x] 1.3 先写配置解析测试，再实现 `DILU_USER_QUESTION_WAIT_MODE=wait_forever|recommended_after_timeout` 和 `DILU_USER_QUESTION_TIMEOUT_SECS`；验证默认无限等待、超时默认 300 且仅接受 `1..=3600` 整数、模式外出现变量仍做语法校验、非法值启动失败不回落
- [x] 1.4 先写整组推荐答卷构造与结算测试，再实现单选恰好一个/多选可为空集的推荐结果构造；验证整组未提交答卷被丢弃后只采用显式推荐项、`other` 恒为 `null`、结果按题目和选项原顺序排列且标记 `recommended_timeout`
- [x] 1.5 在 native 插件注册表实现根交互 Agent 可用的 `ask_user_question` 定义、交互能力标记、无动作授权面、凭据禁问说明和结构化错误映射；验证 `invalid_input`、`interaction_busy`、`interactive_input_unavailable` 的 JSON 同时含英文 `error` 与固定 `code`，其它既有工具错误形状不变
- [x] 1.6 运行 `dilu tool-docs generate` 与 `dilu tool-docs check`；验证生成文档包含请求边界、结果形状、错误码、凭据禁问和答案会写入本地会话并发送给当前模型的隐私说明

## 2. AgentLoop、审批边界与工具可见面

- [x] 2.1 先写问题网关请求/结果通道测试，再实现 AgentLoop 问题网关接口；验证请求携带调用 ID、问题载荷、模式配置和独立一次性应答端，答案来源完整返回，忙时后到请求只返回 `interaction_busy` 不覆盖当前请求，接口缺失返回 `interactive_input_unavailable`，通道断开/应答端丢弃立即以 `cancelled` 结算不悬挂
- [x] 2.2 为运行时配置与问题网关接线先写测试，再实现仅根交互会话注入网关并同时把等待配置交给工具校验和 TUI 展示/计时；验证 headless、btw、通用/角色子代理没有网关且不从父 `ToolContext` 继承，同一配置来源保证工具与 TUI 一致
- [x] 2.3 为问题工具消息追加与会话重放先写测试，再实现持久化接线；验证旧记录格式和版本不变、新问题和带来源结果可重放、失败/取消/超时结果都可从会话记录区分
- [x] 2.4 先写授权与生命周期边界测试，再实现问题通道与动作审批隔离；验证提问不生成审批事件、不写审批缓存、不改变权限档位，问题答案不能让原本不允许的文件/进程/网络动作通过，`pre_tool_use` veto 能按既有路径阻止问题调用且不展示问题，普通 `pre_tool_use`/`post_tool_use` hook、trace 与审计订阅仍可观察调用而不新增事件类型
- [x] 2.5 先写 `dilu run` 工具定义与意外调用测试，再实现 headless 过滤和类型化拒绝；验证 provider 工具定义、`tool_catalog` 和 `tool_search` 都看不到 `ask_user_question`，旧上下文意外调用立即返回带 `code` 的 `interactive_input_unavailable`，即使配置 `recommended_after_timeout` 也不等待且不采用推荐答案
- [x] 2.6 先写交互能力与工具范围测试，再实现统一可见性过滤及 code mode 门面检查；验证根交互 Agent 的直接定义、目录和搜索（包括根启用 code mode 时）包含 `ask_user_question`，通用子代理（无 allowlist）和角色子代理、btw、headless 全部可见面排除它且直接调用返回 `interactive_input_unavailable`，code mode 脚本经 `call_tool` 调用立即返回带 `code` 的 `interactive_input_unavailable` 且不阻塞、不触发审批或审计
- [x] 2.7 先写并发与互斥控制测试，再实现相应状态规则；验证审批待答时问题返回 `interaction_busy`，问题待答或冻结时第二个问题返回 `interaction_busy`，审批到达优先于同一轮问题超时并冻结计时，审批结算后恢复原问题状态和剩余时间，提交/取消/超时/硬打断只有第一个结算生效且晚到事件被忽略

## 3. TUI 问答与使用说明

- [x] 3.1 先写问题表单状态和键盘测试，再实现进度/题号、初始焦点、选项与 `Other` 导航、`Tab`/`Shift+Tab`、`Space`、单选/多选 `Enter`、`Confirm`/`Submit` 动态文案、`Cancel`、严格向前且不可回改和 4000 字符输入上限；验证单选题空 `Other` 不能确认、多选空集合在有选项时可确认、零选项纯文本题要求非空文本、前题确认后不能返回修改
- [x] 3.2 先写鼠标问题操作测试，再实现单击单选即确认、多选单击切换、点击 `Other` 聚焦、点击确认/取消控件和渲染坐标命中；验证空白 `Other` 规则一致、自定义文本原样保留、冻结问题不接收点击且只有当前可见表面接收事件
- [x] 3.3 先写等待显示与计时测试，再实现两种模式推荐标记且不预选、无限模式无超时标识、定时模式单调时钟整组剩余时间、从首次展示开始不随换题重置、审批冻结暂停/恢复剩余时间和到期整组丢弃改用推荐项；验证到期结果只结算一次
- [x] 3.4 先写隐私提示、取消和输入草稿测试，再实现答案去向说明、取消只结算问题而不打断回合、普通输入草稿在打开/取消/回答/超时/打断后保持，以及问题到达时关闭已打开的用量面板、问题待答或被审批冻结时忽略 `Ctrl+O` 且不打开用量面板
- [x] 3.5 先写问题模态接入、布局和终端事件测试，再实现决策区互斥布局、审批到达冻结问题并独占键鼠、审批结算恢复原选择/题号/`Other`/剩余时间、审批下硬打断先拒绝审批再取消问题、问题下 `Esc`/`Ctrl+I`/忙碌首次 `Ctrl+C` 先取消再执行既有语义、`Ctrl+C` 两段式退出不变、审批或问题任一可见时开启鼠标报告并独占路由、所有结算/错误/通道断开/退出路径关闭捕获并恢复终端
- [x] 3.6 更新 `README.md` 的 TUI 键位和等待环境变量说明；验证文档准确说明默认永久等待、`recommended_after_timeout` 的 300 秒默认值与范围、推荐项模式、答案存储与模型发送范围、凭据提醒，并运行文档链接门禁

## 4. 集成验收

- [x] 4.1 增加端到端覆盖，串联模型工具定义、TUI 用户回答与整份提交、会话重放；验证用户答案（含选项顺序和原样 `Other`）在工具结果和恢复后的会话中一致
- [x] 4.2 增加端到端覆盖，验证无限等待可取消并带继续提示，定时模式到期丢弃临时答案、整组采用显式推荐项，且 `answered`/`recommended_timeout`/`cancelled` 三种结算来源可区分
- [x] 4.3 增加端到端覆盖，验证问题回答不改变动作审批结果和缓存、`pre_tool_use` veto 阻止提问、headless 隐藏工具且意外调用立即返回 `interactive_input_unavailable`、子代理看不到该工具、code mode `call_tool` 拒绝且不阻塞
- [x] 4.4 增加端到端覆盖，验证问题模态待答期间后台审批优先展示、问题状态和剩余时间冻结、审批结算后恢复且鼠标路由在优先表面间互斥，以及冻结期间硬打断同时拒绝审批并取消问题
- [x] 4.5 运行 `openspec validate ask-user-question --strict` 和 `make check`；确认严格规格校验与项目全量门禁通过，并记录命令结果摘要
  - 结果：`openspec validate ask-user-question --strict` 输出 `Change 'ask-user-question' is valid`；`make check` 全部通过（fmt、clippy `-D warnings`、workspace 全测、cargo deny、gitleaks、tool-docs check、doclink 0 死链、openspec 38 项 strict、actionlint）。

## Workflow follow-up

- 实现与独立评审完成、`make check` 全绿后，再按 OpenSpec 流程归档；本提案阶段不归档、不提交、不推送。
