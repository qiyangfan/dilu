# lifecycle-hooks Specification

## Purpose

进程外生命周期钩子的能力域：统一事件总线（SessionStart / PreToolUse / PostToolUse）
上的 hooks 订阅者，argv 配置 + 哈希信任闸，扩展只收紧不放宽——deny 即生效，
allow 仅为降噪建议且需审批策略显式授权（ADR-0016）。

## Requirements

### Requirement: 生命周期事件总线

内核 SHALL 在生命周期点发射类型化事件：`SessionStart`（会话首回合开始）、
`PreToolUse`（工具调用执行前、审批判定前）、`PostToolUse`（工具执行完成后）。
事件 SHALL 携带 span 缝字段（耗时、尝试计数）且 SHALL NOT 复制完整工具输入输出
payload。无订阅者时发射成本 SHALL 趋零；hook 执行 SHALL NOT 触发新事件（防环）。

#### Scenario: 无 hooks 配置时零行为变化

- **WHEN** 会话启动且无 hooks 配置文件
- **THEN** 生命周期点照常经过，无订阅者、无额外开销、会话行为与无总线时一致

#### Scenario: hook 执行不递归触发事件

- **WHEN** hook 命令执行
- **THEN** 该执行不触发 PreToolUse / PostToolUse 事件

### Requirement: hooks 配置面

hooks SHALL 以数据文件配置（`.dilu/hooks.json` 项目级），每条 hook 声明事件类型、
可选工具名前缀过滤、argv 数组命令（不走 shell 拼接）。事件以 JSON 经 stdin 传给
hook 命令。配置损坏时 SHALL fail closed 拒载全部 hooks 并返回明确错误。

#### Scenario: 非法配置拒载

- **WHEN** hooks 配置文件不是合法 JSON 或缺少必填字段
- **THEN** 启动被拒绝并返回明确错误（错误文本指明文件与原因），不降级为无 hooks 继续（防攻击者破坏配置以废掉 deny hook）

### Requirement: 哈希信任闸

系统 SHALL 在首次加载 hooks 配置时计算 SHA-256 并记录到 lock 文件
（`.dilu/hooks.lock`）；后续加载若配置哈希与 lock 不一致，SHALL fail closed
拒载全部 hooks，直到用户显式确认变更。lock 记录 SHALL 含哈希值与记录时间。

#### Scenario: 配置变更后拒载（先红后绿：安全边界）

- **WHEN** lock 文件存在且 hooks 配置内容已变更
- **THEN** hooks 拒载，错误文本含「变更需确认」类指引，不执行任何 hook 命令

#### Scenario: 首次加载记录信任基线

- **WHEN** hooks 配置存在且无 lock 文件
- **THEN** 加载 hooks 并写入 lock（哈希 + 时间），hooks 正常生效

### Requirement: hook 执行纳入权限面

hook 命令执行 SHALL 按档位闸判定：只读档会话 SHALL NOT 执行任何 hook 命令；
hook 配置本身 SHALL 受哈希信任闸保护（未确认变更不生效）；hook 进程 SHALL 有硬超时（10 秒），超时按 hook 失败处理。hook 进程环境 SHALL 采用减法：在清空后的环境中仅注入固定白名单变量（PATH、HOME、TMPDIR、TEMP、TMP、LANG、LC_ALL、SYSTEMROOT），SHALL NOT 透传任何名称含 KEY、SECRET 或 TOKEN 组分的环境变量。

#### Scenario: 只读档不执行 hooks（先红后绿：权限判定）

- **WHEN** 只读档会话经过 PreToolUse 生命周期点且存在匹配 hook
- **THEN** hook 命令不执行，工具调用照常走审批引擎，会话不受影响

#### Scenario: hook 进程环境不含敏感变量

- **WHEN** hook 进程启动时会话环境中存在名称含 KEY、SECRET 或 TOKEN 组分的变量
- **THEN** hook 进程环境中不含这些变量，白名单变量照常可用，hook 的 stdin JSON payload 不受影响

### Requirement: deny / allow 语义（扩展只收紧不放宽）

PreToolUse hook 退出码 2 SHALL 拦截本次工具调用（类型化拒绝回会话树）；
退出码 0 SHALL NOT 产生授权效果（审批引擎照常判定）；其他退出码、spawn 失败、
超时 SHALL 只记录不拦截。SessionStart / PostToolUse hook 结果 SHALL NOT 拦截
任何行为。

#### Scenario: deny 拦截工具调用

- **WHEN** PreToolUse hook 以退出码 2 结束且匹配当前工具
- **THEN** 工具不执行，会话树收到拒绝消息（deny 语义，与既有授权拒绝同形态）

#### Scenario: allow 不绕过审批引擎

- **WHEN** PreToolUse hook 以退出码 0 结束
- **THEN** 工具调用照常过审批引擎；只读档下该调用仍被权限矩阵拒绝

#### Scenario: hook 失败不拦截

- **WHEN** hook 命令超时、spawn 失败或以非 0 非 2 退出码结束
- **THEN** 记录失败事实，工具调用照常走审批引擎，不拦截
