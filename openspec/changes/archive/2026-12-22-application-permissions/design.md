# Design

## Context

参见 proposal.md。`dilu-core` 已有统一的 `ToolAction`、`ToolAuthorizer` 与授权前置守卫；当前还没有按权限档位做判断。

## Goals / Non-Goals

**Goals:**

- 在现有授权边界实现三档策略，并让未授权动作沿现有守卫在工具运行前失败。
- 把每个已定义工具动作明确归到读、写或执行类别；新增动作必须显式归类。

**Non-Goals:**

- 定义 OS 沙箱配置、目录白名单、审批缓存或交互式确认流程。
- 让本策略承担模型请求或其他非工具网络调用的权限判断。

## Decisions

1. **复用 `ToolAuthorizer`。** 新策略实现现有 trait，继续使用 `ToolContext::run_authorized`。为每个工具单独写授权器会重复判定并容易漏掉新工具；改造现有守卫则没有必要。
2. **档位按操作范围递增。** `ReadOnly` 只放行本地读文件和文件搜索；`WorkspaceWrite` 加入文件写入和锚点编辑；`CommandExecution` 放行全部当前工具动作。`WebSearch` 归到执行档，因为查询内容会发往外部服务；只读档不应静默外传数据。
3. **默认最小权限。** `ApplicationAuthorizer::default()` 使用 `ReadOnly`。调用方可显式选择其他档位；不提供隐式提升、按目录例外或自动审批。
4. **分类匹配保持穷尽。** 内部把 `ToolAction` 映射到读、写、执行类别，用穷尽 `match` 促使新增工具动作必须明确分类。沙箱强度与应用授权档位保持正交，符合 ADR-0005。

## Risks / Trade-offs

- [Risk] 用户可能认为网页搜索属于只读。→ 它会把查询发送到外部服务，因此要求执行档；说明此规则并由测试固定。
- [Risk] 应用层策略不限制已放行 Bash 命令在操作系统中的能力。→ 只读档默认拒绝 Bash；OS 沙箱与网络限制仍属于 M2，产品不得把本策略描述为系统隔离。

## Migration Plan

当前没有配置文件或调用方依赖旧的授权档位。默认授权从无具体策略转为只读；需要写文件或执行命令的调用方必须显式选择对应档位。现有自定义 `ToolAuthorizer` 实现不受影响。

## Open Questions

无。
