# Proposal: built-in-subagent-roles

## Why

现有 `delegate` 只提供通用子代理，调用方每次都要重复说明角色边界；项目没有可复用的专职研究、审查和实现代理。新增少量内置角色，让委派目标、可用工具和权限边界在模型调用前就明确，并继续由父代理整合结果。

## What Changes

- 为 `delegate` 增加可选 `profile`，内置 `research`、`review`、`implement` 三类；省略该字段时保持现有通用委派行为。
- 为每类 profile 配置英文角色提示词、工具允许列表和后台执行规则；工具范围是父代理有效工具面的子集，提示词不能改变权限。父代理与子代理共享任务预算和有效执行策略，工具调用次数不单独触发熔断。
- 将默认提示词作为仓库内 Markdown 数据资源提供，并允许通过 `DILU_AGENT_PROMPTS_DIR` 显式覆盖；提示词覆盖只替换角色指令文本，不改工具允许列表或父会话授权。
- 让子代理结果标明所用 profile，并维持现有子代理 journal 与父会话结果记录方式。

## Non-goals

- 不新增公开第三方 agent 插件 API。
- 不允许提示词文件配置工具授权、权限档位或委派深度。
- 不改变未指定 `profile` 时的通用委托路径、工具范围与结果结构；预算按统一任务预算策略执行。

## Capabilities

### New Capabilities

无。

### Modified Capabilities

- `subagent-delegate`：增加内置角色选择、角色工具边界、提示词数据文件覆盖与角色执行约束。

## Impact

- `dilu-core`：通过共享的父子执行策略组装子代理，按 profile 收紧工具面与后台规则，并统一任务预算与上下文压缩策略。
- `dilu`：解析可选提示词目录并加载角色提示词；新增仓库内默认提示词资源。
- `docs/tools.md`：记录角色用途、权限和输入字段。
- 兼容性：旧调用不含 `profile` 时仍走通用委托路径；会话格式不变；不新增依赖。
- 受 ADR-0016（提示词作为 L1 数据文件、native 插件契约）和 ADR-0018（子代理运行边界）约束。
