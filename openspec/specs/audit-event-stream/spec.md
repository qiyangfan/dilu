# audit-event-stream Specification

## Purpose

审计决策事件流是安全口径的永久在线记录：把每次工具授权判定（放行/拒绝/
存疑，含 hook 否决）、后台任务生命周期与模型回合完成落成项目内 JSONL 账本
（`.dilu/audit-<pid>.jsonl`），每行单调序号、只含摘要不含原文。它与 trace
订阅者消费同一条事件总线（语义分开：审计=安全口径不可关，trace=诊断口径
可关），宪法 Article 8 约束其无任何外发路径（OTLP/JSONL 导出值域锁死 none）。
写入 fail-open：审计失效不阻断会话，但必须显式告警。

## Requirements

### Requirement: 审计流默认开启且不可配置关闭

审计订阅者 SHALL 默认启用：项目内无 `.dilu/audit.json` 时即启用并落盘
`.dilu/audit-<pid>.jsonl`。配置 SHALL NOT 提供 `enabled: false` 关闭通道；
`enabled` 字段值域 SHALL 锁定 `true`（出现 false 或其他值按配置损坏处理，
仍保持启用并告警）。`export` 字段值域 SHALL 锁定 `"none"`，出现其他值
按配置损坏处理（审计保持本地启用，不产生外发路径）。

#### Scenario: 无配置文件即启用

- **WHEN** 会话启动且项目内无 `.dilu/audit.json`
- **THEN** 创建 `.dilu/audit-<pid>.jsonl`，授权决策事件逐行落入该文件

#### Scenario: 配置试图关闭审计

- **WHEN** `.dilu/audit.json` 含 `{"enabled": false}`
- **THEN** 审计保持启用并输出警告，审计文件照常落盘

#### Scenario: 非法导出配置

- **WHEN** `.dilu/audit.json` 含 `"export": "otlp"`
- **THEN** 不出现任何网络外发路径，审计保持本地落盘并输出配置损坏警告

### Requirement: 记决策而非调用

每个工具授权判定 SHALL 产生一条审计决策事件，字段含：时间戳、序号、
动作类型、目标摘要（SHA-256 前 16 hex；一律只落摘要，不落路径原文）、
决策（allowed / denied / indeterminate）、决策来源。事件 SHALL NOT 含命令
原文、文件内容或凭据。

#### Scenario: 档位判定产生决策事件

- **WHEN** 只读档位会话请求执行命令被拒
- **THEN** 审计流追加一条 denied 决策事件，来源为 `application_tier`，
  含动作类型与命令摘要，不含命令原文

#### Scenario: hook 否决产生决策事件

- **WHEN** PreToolUse hook 否决一次工具调用
- **THEN** 审计流追加一条 denied 决策事件，来源为 `hook_veto`

#### Scenario: 放行同样留痕

- **WHEN** 命令执行档位会话执行一次 bash 命令成功
- **THEN** 审计流追加一条 allowed 决策事件，来源为 `application_tier`

### Requirement: 后台任务生命周期事件

后台任务启动 SHALL 产生 started 事件（含命令摘要）；任务被观测到退出时
SHALL 产生 exited 事件（含退出码）。两者均进审计流，SHALL NOT 含命令原文。

#### Scenario: 后台任务两行留痕

- **WHEN** bash 命令超时转后台，随后 status 查询观测到其退出码 0
- **THEN** 审计流含一条 background_task_started（命令 digest）与一条
  background_task_exited（exit_code 0）

### Requirement: 模型回合完成事件

每次模型请求完成 SHALL 产生一条 provider_completed 事件进审计流，字段含
模型标识、耗时与输出 token 数；SHALL NOT 含请求或响应内容原文。该事件与
决策、生命周期事件共用同一序号单调递增的审计流。

#### Scenario: 父子回合都留痕

- **WHEN** 一次委托产生父会话两回合与子代理两回合，且父会话启用审计
- **THEN** 审计流含四条 provider_completed 事件（父与子各两回合），
  序号单调递增，无任何消息原文

### Requirement: 审计写入 fail-open、启用告警显式

审计单条写盘失败 SHALL 只丢弃该条并输出警告，SHALL NOT 阻断会话。
审计文件创建失败 SHALL 在启动时输出明确的 unavailable 警告（不静默降级），
会话照常运行。每行 SHALL 含单调递增序号，供下游检测丢条。

#### Scenario: 写失败不阻断

- **WHEN** 审计写入返回错误（如磁盘满、句柄失效）
- **THEN** 该条丢弃并警告，会话继续，后续事件重新尝试落盘
  （Unix 上 append 句柄对已删除文件的写入可能静默落入已删除的 inode，
  此种情况不产生错误也不告警，属平台行为，不视为缺陷）

#### Scenario: 创建失败显式告警

- **WHEN** `.dilu` 目录不可写导致审计文件无法创建
- **THEN** 启动输出 audit stream unavailable 警告，会话正常运行

### Requirement: 无外发路径

审计数据 SHALL 只落项目内本地文件；OTLP 或任何远端导出 SHALL NOT 在本能力域
存在（与 trace-subscriber 同口径，宪法 Article 8）。

#### Scenario: 审计文件永不外发

- **WHEN** 任意配置组合下会话运行
- **THEN** 不存在任何把审计数据发往网络的法律路径（值域锁死 + 无导出代码）
