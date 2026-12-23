# btw-side-channel — 旁路提问

## ADDED Requirements

### Requirement: btw 问答在独立上下文执行

btw 提问 SHALL以主对话当前模型视图（overlay 应用后的活跃分支消息快照）为背景，
在独立内存日志中运行一轮零工具的受限代理循环；问答不产生任何
`agent.message` 记录，主对话后续请求的消息序列不含 btw 内容。

#### Scenario: btw 答案不进入主对话上下文

- **WHEN** 用户在主会话中发起 btw 提问并得到回答
- **THEN** 主对话的下一轮模型请求消息序列与未发生 btw 时逐条一致（不含 btw 问答）
- **AND** 会话文件中无对应 `agent.message` 记录

#### Scenario: btw 看到主对话当前视图

- **WHEN** btw 提问发生时主对话存在被摘要覆盖层映射的消息
- **THEN** btw 的背景上下文与主对话模型当前看到的视图一致（覆盖层已应用）

### Requirement: btw 问答落盘为旁路记录

每次 btw 问答 SHALL以两条 `agent.btw` kind 记录（question / answer）追加到会话文件，
parent 接提问时点的活跃分支 tip；记录为 append-only，重开与会话导出
不因该类记录改变活跃分支还原结果。

#### Scenario: btw 记录持久且不影响活跃分支

- **WHEN** btw 问答完成后会话被关闭并重新打开
- **THEN** 会话文件仍含这两条 `agent.btw` 记录（原始记录永不删）
- **AND** 重开后的活跃分支消息序列与 btw 发生前一致

### Requirement: 带回主对话须用户显式动作且经注入通道

btw 问答 MUST 只能由用户显式带回；带回内容（问题与答案的格式化文本）经运行中注入
队列进入主对话，复用工具边界注入的全部语义（打断不消费、边界注入、TUI 对账）；
带回动作不绕过注入通道直接写主对话日志。

#### Scenario: 带回后主对话在工具边界收到 btw 内容

- **WHEN** 用户对一条 btw 问答执行带回动作，且主对话随后发生工具调用回合
- **THEN** 主对话在下一个工具边界收到一条带 `[btw]` 标记的 user 消息，
  内容含问题与答案文本

#### Scenario: 主对话忙碌时仍可发起 btw 与带回

- **WHEN** 主对话回合运行中用户发起 btw 提问或带回动作
- **THEN** 动作被接受并在当前回合结束后按序处理（不要求空闲状态）
- **AND** 动作响应不改变主回合的收尾状态机
