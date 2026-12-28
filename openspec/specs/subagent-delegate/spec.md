# subagent-delegate Specification

## Purpose

子代理委托能力域：委托深度封顶、权限只减不增、预算熔断、后台化与完成回调、内置角色
profile（research/review/implement）与角色提示词数据资源（ADR-0018，宪法 Article 6）。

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

每个自主任务 SHALL 受明确的 token 与模型轮次预算约束，并在预算耗尽时停止后续模型或工具执行。子代理默认 SHALL 消耗父任务剩余预算；父代理可为单次委托分配更小的子预算，子代理的消耗 SHALL 计入父任务总预算。系统 SHALL NOT 仅因达到固定工具调用次数而停止任务，角色 profile SHALL NOT 施加低于父任务预算的独立工具次数上限。

#### Scenario: 子代理工具调用超过 8 次

- **WHEN** 子代理已调用工具超过 8 次，但 token 与模型轮次预算仍有余量
- **THEN** 系统继续执行，不因工具调用计数单独熔断

#### Scenario: 自主任务预算耗尽

- **WHEN** 主代理或子代理达到任务 token 或模型轮次预算
- **THEN** 系统停止后续模型与工具执行，并返回已完成工作摘要及预算耗尽原因

#### Scenario: 子代理使用父任务剩余预算

- **WHEN** 父代理未为委托指定更小的子预算
- **THEN** 子代理使用父任务剩余预算，且其资源消耗从同一任务预算中扣除

#### Scenario: 父代理为子代理缩小预算

- **WHEN** 父代理为委托指定小于剩余任务预算的子预算
- **THEN** 子代理在该子预算耗尽时停止，且未使用部分仍归父任务预算所有

### Requirement: 子代理后台化与完成回调

系统 SHALL 支持 `background: true` 把子代理转入后台执行，SHALL 在后台子代理完成后记录完成事件（含任务 id、状态与结果摘要），且 SHALL 保证硬打断不影响已后台化的子代理；完成事件 SHALL 可被宿主取走并在下一回合注入主对话，注入 SHALL NOT 抢占当前生成。完成事件暂存于 delegate 工具的完成事件槽（`take_completed_events`），供回合注入使用；后台子代理任务本体 SHALL 同时登记进统一后台任务表并对其状态查询可见（见 tools 能力「Background task status is queryable」，`kind` 为 `delegate`），完成时 SHALL 更新该表内任务状态与结果摘要。

#### Scenario: 后台子代理穿越前台打断

- **WHEN** 前台 turn 被硬打断，同时存在运行中的后台子代理
- **THEN** 后台子代理继续运行至完成并记录完成事件

#### Scenario: 完成事件可取走

- **WHEN** 后台子代理完成
- **THEN** 完成事件含任务 id、状态与结果摘要，宿主经 `take_completed_events`
  取走后槽清空，不影响后续事件

#### Scenario: 后台子代理在后台任务状态中可见

- **WHEN** 后台子代理运行中或已完成
- **THEN** `background_status` / `background_list` 返回该任务条目，`kind` 为 `delegate`，完成态附结果摘要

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

### Requirement: 子代理角色选择

`delegate` SHALL 支持 `research`、`review`、`implement` 三个内置 profile。未提供 profile 时 SHALL 保持现有通用委托行为；不支持的 profile SHALL 在启动子代理前拒绝。

#### Scenario: 选择受支持的 profile

- **WHEN** 父代理为委托指定 `research`、`review` 或 `implement`
- **THEN** 子代理使用对应角色约束执行任务，并在结果中标明 profile

#### Scenario: 未指定 profile

- **WHEN** 旧调用只提交任务 prompt，没有 profile 字段
- **THEN** 系统按现有通用委托语义执行

#### Scenario: 拒绝未知 profile

- **WHEN** 委托指定未注册的 profile
- **THEN** 系统不启动子代理，并返回类型化输入错误

### Requirement: 角色工具范围受父执行策略约束

子代理 SHALL 获得父代理当前有效工具面与 profile 允许工具的交集。子代理 SHALL 继承父代理的权限档位、审批拦截器与询问网关、sandbox 和审计策略；profile 只能进一步收紧工具范围和执行策略。提示词或 profile 文件 SHALL NOT 扩大工具面、权限、审批授权、委托深度或任务预算。

#### Scenario: 研究角色使用允许的只读能力

- **WHEN** `research` profile 在父代理授权允许的范围内读取工作区或执行网页搜索
- **THEN** 系统执行该只读能力，且不向该子代理开放写入、命令执行或再次委托工具

#### Scenario: 研究角色请求写入

- **WHEN** `research` profile 请求写文件、编辑文件或运行命令
- **THEN** 系统拒绝调用，即使父代理本身允许这些动作

#### Scenario: 实现角色不突破父代理权限

- **WHEN** `implement` profile 请求父代理有效工具面或权限不允许的动作
- **THEN** 系统拒绝该动作并将拒绝结果返回子代理

#### Scenario: 子代理遵守父代理审批策略

- **WHEN** 父代理的审批策略要求对某项工具动作拒绝或询问
- **THEN** 子代理对同一动作应用相同的审批拦截与询问策略，不能因委托绕过

#### Scenario: 子代理继承父代理 sandbox 与审计

- **WHEN** 子代理执行需要 sandbox 或审计记录的工具动作
- **THEN** 动作使用父代理继承的 sandbox 策略，授权判定进入同一审计链

### Requirement: 研究角色返回可核验依据

`research` profile SHALL 聚焦分配的问题，区分已核实事实与未核实事项，并对工作区结论提供文件位置依据；该角色 SHALL NOT 修改工作区文件。

#### Scenario: 研究发现有来源

- **WHEN** 研究结果依据工作区文件或可用搜索结果
- **THEN** 返回精简结论及可定位的来源信息

#### Scenario: 无法核实结论

- **WHEN** 现有工具无法验证某项判断
- **THEN** 明确标为未核实，不将推断表述为事实

### Requirement: 审查角色只报告已核实缺陷

`review` profile SHALL 只检查委托明确指定的变更范围，报告已由代码或测试证据支持的问题及其位置、影响和修复方向；该角色 SHALL NOT 修改工作区文件。

#### Scenario: 找到已核实问题

- **WHEN** 审查范围内存在可由代码或测试证据确认的缺陷
- **THEN** 返回每项问题的位置、影响和具体修复方向

#### Scenario: 没有已核实问题

- **WHEN** 审查完成且未发现可证实缺陷
- **THEN** 明确报告未发现已核实问题，不以猜测填充结果

### Requirement: 实现角色受限执行分配任务

`implement` profile SHALL 只完成父代理分配的任务，遵循工作区项目指令，并在结果中报告实际修改路径与实际执行的验证；其权限 SHALL 不宽于父会话。

#### Scenario: 实现任务并报告验证

- **WHEN** 父代理分配实现任务且现有权限允许所需动作
- **THEN** 子代理完成该范围内的修改，并报告修改路径和实际验证结果

### Requirement: 角色后台执行策略

`research` profile SHALL 支持后台执行；`review` 和 `implement` SHALL 只允许前台执行，并 SHALL 在子代理启动前拒绝后台请求。

#### Scenario: 后台启动研究角色

- **WHEN** 父代理为 `research` profile 请求 `background: true` 且父会话授权允许
- **THEN** 子代理进入既有后台任务路径，并在完成后向父会话提供结果摘要

#### Scenario: 后台启动审查角色

- **WHEN** 父代理为 `review` profile 请求 `background: true`
- **THEN** 系统在子代理启动前返回类型化输入错误

#### Scenario: 后台启动实现角色

- **WHEN** 父代理为 `implement` profile 请求 `background: true`
- **THEN** 系统在执行任何修改前返回类型化输入错误

### Requirement: 角色提示词使用数据资源

系统 SHALL 为每个内置 profile 提供独立的英文提示词数据资源。未配置覆盖目录时 SHALL 使用随程序提供的默认资源；配置覆盖目录后，匹配角色的非空有效文件 SHALL 在后续委托时生效，且只能覆盖提示词文本。

#### Scenario: 使用默认角色提示词

- **WHEN** 未设置 `DILU_AGENT_PROMPTS_DIR` 且请求一个内置 profile
- **THEN** 系统使用该 profile 的默认英文提示词

#### Scenario: 使用外部提示词覆盖

- **WHEN** `DILU_AGENT_PROMPTS_DIR` 指向有效目录，且其中存在对应角色的有效 Markdown 文件
- **THEN** 后续该角色委托使用文件内容，权限和工具范围保持由 profile 元数据决定

#### Scenario: 覆盖提示词无效

- **WHEN** 对应角色的覆盖文件存在但为空、无法读取或不是有效 UTF-8
- **THEN** 系统不启动该子代理，并返回明确的配置错误

### Requirement: 子代理上下文隔离与内存压缩

每个子代理 SHALL 使用独立的任务内存 journal，不复制父会话消息历史；父会话 SHALL 只接收委托调用和子代理最终摘要。子代理 SHALL 继承父代理配置的上下文 token 阈值；超过阈值时 SHALL 使用内存 summary overlay 压缩模型视图，且 SHALL 保留子代理 journal 中的原始消息直至本次委托结束。

#### Scenario: 子代理轨迹与父会话隔离

- **WHEN** 子代理执行多个模型轮次和工具调用
- **THEN** 中间消息保留在子代理 journal，父会话只记录委托调用和最终摘要

#### Scenario: 子代理上下文超过配置阈值

- **WHEN** 子代理模型视图超过继承的上下文 token 阈值且摘要执行成功
- **THEN** 后续模型请求使用覆盖层压缩后的视图，原始子代理消息仍可从本次内存 journal 读取

#### Scenario: 子代理摘要执行失败

- **WHEN** 子代理上下文摘要执行失败
- **THEN** 系统保留原始上下文并按现有摘要失败熔断规则处理
