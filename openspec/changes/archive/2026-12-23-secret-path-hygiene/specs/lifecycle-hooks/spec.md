# delta：lifecycle-hooks

## MODIFIED Requirements

### Requirement: hook 执行纳入权限面

hook 命令执行 SHALL 按档位闸判定：只读档会话 SHALL NOT 执行任何 hook 命令；
hook 配置本身 SHALL 受哈希信任闸保护（未确认变更不生效）；hook 进程 SHALL 有硬超时（10 秒），超时按 hook 失败处理。hook 进程环境 SHALL 采用减法：在清空后的环境中仅注入固定白名单变量（PATH、HOME、TMPDIR、TEMP、TMP、LANG、LC_ALL、SYSTEMROOT），SHALL NOT 透传任何名称含 KEY、SECRET 或 TOKEN 组分的环境变量。

#### Scenario: 只读档不执行 hooks（先红后绿：权限判定）

- **WHEN** 只读档会话经过 PreToolUse 生命周期点且存在匹配 hook
- **THEN** hook 命令不执行，工具调用照常走审批引擎，会话不受影响

#### Scenario: hook 进程环境不含敏感变量

- **WHEN** hook 进程启动时会话环境中存在名称含 KEY、SECRET 或 TOKEN 组分的变量
- **THEN** hook 进程环境中不含这些变量，白名单变量照常可用，hook 的 stdin JSON payload 不受影响
