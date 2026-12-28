# Proposal

## Why

2026-12-27 全仓评审修复批次落地了两处行为契约变更（delegate.rs 收敛F、background.rs 收敛E），代码与测试已全绿，但主规格仍停留在旧行为口径：`subagent-delegate` 明文写着完成事件「独立于 bash 后台进程表」，且后台子代理继承面未入规格；`tools` 的后台状态查询要求只描述 bash 任务。规格是行为唯一权威口径（宪法治理分层），须随 openspec change 同步，否则规格与实现漂移。

## What Changes

- `subagent-delegate`：新增要求「后台子代理继承面与前台一致」（审批拦截器/网关、任务预算、事件总线、沙箱工厂、符号增强器、项目指令、上下文 token 阈值、折叠闸门配置、上下文守护档位配置、后台任务表全量继承；档位仍按「权限只减不增」既有要求收敛）。
- `subagent-delegate`：改写「子代理后台化与完成回调」中「事件暂存独立于 bash 后台进程表」的表述——完成事件槽（`take_completed_events`）仍独立供回合注入，但后台子代理任务本体同步登记进统一后台任务表并对状态查询可见（`kind` 为 `delegate`）。
- `tools`：修改「Background task status is queryable」——状态列表与单任务查询 SHALL 覆盖 bash 与 delegate 两类任务，delegate 条目带 `kind: "delegate"` 字段、命令字段为提示词摘要、完成态附结果摘要；bash 条目形态不变（无 `kind` 字段，含 exit_code 与捕获输出）。

## Capabilities

### New Capabilities

（无——本 change 只同步既有能力的规格口径，不引入新行为域。）

### Modified Capabilities

- `subagent-delegate`：新增后台继承面一致性要求；修改「子代理后台化与完成回调」的任务表口径。
- `tools`：修改「Background task status is queryable」覆盖 delegate 型任务条目。

## Impact

- 纯规格同步：不改任何生产代码。代码事实已存在（`crates/dilu-core/src/tools/delegate.rs` 的 `InheritedSeams`、`crates/dilu-core/src/tools/background.rs` 的 `delegate_tasks` 段与 `insert_delegate`/`complete_delegate`/`status`/`list`）。
- 归档后 `openspec/specs/subagent-delegate/spec.md` 与 `openspec/specs/tools/spec.md` 更新，`spec-check` 门禁覆盖新口径。
- code_mode 档位收紧的规格缺口**不在本 change**：主规格尚无 code_mode 要求，待未来给 code_mode 立规格的 change 一并带上。
