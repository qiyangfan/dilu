# ADR-0009：M0 crate 边界与初始 workspace 划分

- 状态：已接受（2026-12-22）
- 依据：ADR-0001；ROADMAP M0；宪法 Article 1、4、9

## 决策

M0 采用四个有实际代码职责的 crate：

| crate | 职责 | 依赖方向 |
|---|---|---|
| `dilu` | 单一可执行入口、CLI 与 TUI 组合 | 依赖下列库 crate，不被其反向依赖 |
| `dilu-core` | agent 循环、工具契约与调度、应用层权限判定 | 不依赖界面、会话存储或具体模型协议 |
| `dilu-session` | 版本化会话事件、JSONL 持久化、父指针与压缩 overlay | 不依赖模型协议或界面 |
| `dilu-providers` | Anthropic Messages、OpenAI Chat/Responses、Gemini 与本地端点适配 | 依赖核心定义的模型请求/响应契约 |

M0 的文件工具与 bash 实现在 `dilu-core` 的工具模块；网页搜索作为显式工具能力实现。TUI 和 CLI 同属 `dilu`，现阶段没有足够独立的复用或安全边界支持再拆 crate。

M1 在 MCP 能力落地时新增 `dilu-mcp`；M2 只有在平台 API 与 `unsafe` 封装落地时新增 `dilu-sandbox`，将平台调用集中在该 crate 的 sandbox 模块。审计、配置、技能和审批先按实际复用关系落在现有 crate；出现独立依赖或清晰所有权边界时，再以新 ADR 调整，不预建空 crate。

依赖只能由 `dilu` 指向能力库；`dilu-core` 不得依赖 `dilu-session`、`dilu-providers`、`dilu-mcp` 或界面。跨 crate 交互通过核心定义的类型与 trait 完成，避免协议类型泄漏到应用公共边界。

## 被否决的备选

- **九个 crate 一次铺满**：职责边界尚未由代码验证，会增加空 crate、依赖编排与编译维护成本；否决。
- **继续使用一个 crate**：初期最省事，但会让模型协议、会话格式、循环和界面共享同一编译边界，M0 的关键独立性无法检查；否决。

## 翻转触发条件

若 M0 实现证明四个边界造成循环依赖、重复的传输类型，或显著妨碍单二进制组合，则在新增 ADR 后合并有问题的边界；若 M1/M2 新能力出现独立平台依赖、安全封装或可单独验证的所有权边界，则按本决策新增 crate。任何改动都须保持单二进制发布、旧会话可读和协议中立。

## 后果

- M0 的 crate 划分任务完成；workspace 需包含四个实际有代码的 crate，而非占位空 crate。
- `dilu-core` 的协议与会话边界必须由编译依赖关系验证。
- sandbox 的新增 `unsafe` 代码须遵守宪法 Article 9：逐块 SAFETY 注释并集中封装；其具体 API 与平台差异留待 M2 的行为 change 和实现设计。
