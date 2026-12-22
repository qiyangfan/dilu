# Proposal

## Why

工具当前只有可注入的授权接口，没有可直接使用的权限策略。M0 需要明确的读、写、执行三档应用层授权，让工具行为按同一策略判定并默认拒绝越档操作。

## What Changes

- 增加三档授权策略：只读、工作区写入、命令执行；较高档包含较低档的本地操作。
- 将文件读取和文件搜索列为只读；写入与锚点编辑列为写入；bash 与网页搜索列为执行。
- 默认使用只读档；未获当前档允许的动作由现有授权守卫拒绝。
- 本 change 只负责应用层判定，不声称提供操作系统隔离。

## Capabilities

### New Capabilities

- `application-permissions`: 按读、写、执行三档控制工具动作。

### Modified Capabilities

- 无。

## Non-goals

- 实现 OS 沙箱、网络代理、审批弹窗、授权缓存、静态命令分析或目录级例外。
- 修改文件工具、bash 或搜索工具本身的执行方式。

## Impact

- 在 `dilu-core` 的既有 `ToolAuthorizer` 边界增加默认应用策略和三档配置。
- 依据宪法 Article 2 与 ADR-0005；不新增依赖。
