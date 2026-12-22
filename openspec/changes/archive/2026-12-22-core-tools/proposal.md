# Proposal

## Why

M0 has no callable tools, so the agent cannot inspect or change a project or run a command. The core needs a small built-in tool set with one authorization boundary and predictable failure behavior.

## What Changes

- 在 `dilu-core` 中提供文件读取、写入、哈希锚点编辑、Bash 和文件搜索工具；每个工具都注册为 native 插件，并声明唯一标识、权限集合和模型可用的输入定义。
- 通过共享 native 插件注册表注册内置工具；重复标识必须拒绝，调用方只能取得已注册工具的定义。
- 提供显式网页搜索工具，由配置好的 Gemini Google Search grounding 适配器支持；不得静默改用其他服务。
- 在工具访问文件、启动进程或发送网页请求前要求明确授权；缺少授权或无法判断时拒绝执行。
- 返回结构化结果和错误，供 agent 处理过期编辑锚点、无效路径、拒绝操作和搜索服务不可用等情况。

### Non-goals

- Implementing the three-tier permission policy, OS sandboxing, network egress controls, persistent terminal sessions, or background jobs.
- Implementing a generic web scraper or search fallback, storing provider credentials, or adding native search adapters for other model vendors in this change.
- Adding bulk tool execution, language-server edits, or deleting project data.

## Capabilities

### New Capabilities

- `tools`: Provides the built-in project tools and requires authorization before their side effects.

### Modified Capabilities

- None.

## Impact

- `dilu-core` 工具契约与实现；提供方和其他 M0 能力也使用同一内部 native 插件契约和注册表。M0 `application-permissions` change 提供授权策略。
- `dilu-providers` gains an adapter for Gemini's native Google Search grounding, using the existing Gemini API credential supplied by its caller and returning cited sources. No separate search-service dependency or credential is introduced.
- Adds `cap-std` for workspace-scoped filesystem access and `sha2` for stable edit anchors; the search adapter reuses the existing HTTP and JSON dependencies.
- 相关决策：ADR-0005（fail-closed 安全与权限/沙箱分离）、ADR-0009（`dilu-core` 负责文件工具和 Bash，网页搜索必须显式启用）、ADR-0012（provider HTTP 传输）以及 ADR-0016（共享 native 插件注册表）。
