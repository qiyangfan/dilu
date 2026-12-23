# subagent-delegate Specification

## Purpose

子代理委托能力域：委托深度封顶、权限只减不增、预算熔断、后台化与完成回调（ADR-0018，宪法 Article 6）。

## Requirements

### Requirement: 委托深度封顶

系统 SHALL 把子代理委托链限制为最多两次委托（父会话第 0 层 → 子代理第 1 层 →
孙代理第 2 层；`MAX_DELEGATION_DEPTH = 2`），SHALL 在已达上限时拒绝再次委托并返回
类型化错误；拒绝 SHALL NOT 消耗子代理预算。

#### Scenario: 子代理内再委托被拒绝

- **WHEN** 第 1 层子代理请求执行 delegate 工具
- **THEN** 调用被拒绝，返回委托深度超限的确定性错误文本

#### Scenario: 父会话正常委托一层

- **WHEN** 父会话（第 0 层）请求委托且档位允许
- **THEN** 子代理启动并返回其最终文本

### Requirement: 权限只减不增

子代理权限 SHALL 强制继承父会话档位，SHALL 只接受比父会话更严的显式降档请求；请求
比父会话更宽的档位时系统 SHALL 按继承档位执行。权限判定 SHALL 与既有三档矩阵一致
（只读/写档拒绝执行类动作）。

#### Scenario: 请求更宽档位被降级为继承档

- **WHEN** 父会话为写档（WorkspaceWrite），子代理请求执行档（CommandExecution）
- **THEN** 子代理实际以写档运行，且其执行类工具调用被拒绝

#### Scenario: 显式降档被接受

- **WHEN** 父会话为执行档，子代理请求只读档
- **THEN** 子代理以只读档运行，写文件被拒绝

### Requirement: 子代理预算熔断

每个子代理 SHALL 受单回合工具调用上限（8 次）约束，SHALL 在超限时停止并返回已完成的
工作摘要；该上限 SHALL 独立于父会话的每回合 16 次上限。

#### Scenario: 子代理工具调用超过 8 次

- **WHEN** 子代理第 9 次请求工具调用
- **THEN** 循环终止，返回超限提示与已有工作摘要，不发生第 9 次调用

### Requirement: 子代理后台化与完成回调

系统 SHALL 支持 `background: true` 把子代理转入后台执行，SHALL 在后台子代理完成后
记录完成事件（含任务 id、状态与结果摘要），且 SHALL 保证硬打断不影响已后台化的
子代理；完成事件 SHALL 可被宿主取走并在下一回合注入主对话，注入 SHALL NOT 抢占
当前生成。事件暂存于 delegate 工具的完成事件槽（`take_completed_events`），
独立于 bash 后台进程表；统一事件总线不在本 change 范围（M3 候选）。

#### Scenario: 后台子代理穿越前台打断

- **WHEN** 前台 turn 被硬打断，同时存在运行中的后台子代理
- **THEN** 后台子代理继续运行至完成并记录完成事件

#### Scenario: 完成事件可取走

- **WHEN** 后台子代理完成
- **THEN** 完成事件含任务 id、状态与结果摘要，宿主经 `take_completed_events`
  取走后槽清空，不影响后续事件
