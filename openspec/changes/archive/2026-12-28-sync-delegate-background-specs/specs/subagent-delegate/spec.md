# subagent-delegate Delta

## ADDED Requirements

### Requirement: 后台子代理继承面与前台一致

后台委托 SHALL 与前台委托共享同一继承面：后台子代理构建的执行上下文 SHALL 全量继承父代理的审批拦截器与审批网关、任务预算、事件总线、沙箱工厂、符号导航增强器、项目指令、上下文 token 阈值、折叠闸门配置、上下文守护档位配置与后台任务表；权限档位 SHALL 按「权限只减不增」的既有要求收敛。后台链路 SHALL NOT 因线程内重建而缺失任一继承项，后台子代理的行为 SHALL 与同参数前台委托一致。

#### Scenario: 后台子代理继承项目指令与压缩配置

- **WHEN** 父代理以 `background: true` 发起委托，父上下文配置了项目指令、上下文 token 阈值与折叠闸门/守护档位配置
- **THEN** 后台子代理的执行上下文含相同的项目指令与压缩配置，行为与同参数前台委托一致

#### Scenario: 后台子代理继承审批与事件面

- **WHEN** 父上下文带审批拦截器/审批网关与事件总线，后台子代理执行工具调用
- **THEN** 调用经过相同的审批面并向同一事件总线发出事件

#### Scenario: 后台子代理获得后台任务表

- **WHEN** 父上下文持有后台任务表且后台子代理启动
- **THEN** 子代理可使用后台任务能力并向同一任务表登记任务

## MODIFIED Requirements

### Requirement: 子代理后台化与完成回调

系统 SHALL 支持 `background: true` 把子代理转入后台执行，SHALL 在后台子代理完成后记录完成事件（含任务 id、状态与结果摘要），且 SHALL 保证硬打断不影响已后台化的子代理；完成事件 SHALL 可被宿主取走并在下一回合注入主对话，注入 SHALL NOT 抢占当前生成。完成事件暂存于 delegate 工具的完成事件槽（`take_completed_events`），供回合注入使用；后台子代理任务本体 SHALL 同时登记进统一后台任务表并对其状态查询可见（见 tools 能力「Background task status is queryable」，`kind` 为 `delegate`），完成时 SHALL 更新该表内任务状态与结果摘要。

#### Scenario: 后台子代理穿越前台打断

- **WHEN** 前台 turn 被硬打断，同时存在运行中的后台子代理
- **THEN** 后台子代理继续运行至完成并记录完成事件

#### Scenario: 完成事件可取走

- **WHEN** 后台子代理完成
- **THEN** 完成事件含任务 id、状态与结果摘要，宿主经 `take_completed_events` 取走后槽清空，不影响后续事件

#### Scenario: 后台子代理在后台任务状态中可见

- **WHEN** 后台子代理运行中或已完成
- **THEN** `background_status` / `background_list` 返回该任务条目，`kind` 为 `delegate`，完成态附结果摘要
