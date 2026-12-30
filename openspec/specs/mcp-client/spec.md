# mcp-client Specification

## Purpose

定义 dilu 作为 MCP 客户端通过 stdio 子进程接入外部 MCP 服务器的行为契约：连接建立
有界且错误不泄漏凭据，服务器工具按 `mcp.<server>.<tool>` 命名空间投影为原生工具并
注册进插件注册表，调用一律按执行类权限审批，服务器不可用时降级为警告不阻断启动。
对应 ADR-0006 薄封装决策；OAuth 与 HTTP 传输、服务器白名单治理属 M2 范围。

## Requirements

### Requirement: stdio 连接建立有界且参数不泄漏

系统 SHALL 通过 stdio 子进程与配置指定的 MCP 服务器建立连接，SHALL 对 initialize 握手全程
施加超时上限，SHALL 在子进程启动失败、握手失败或握手超时时返回类型化错误；错误文本 SHALL
只含错误类别与配置的服务器名，SHALL NOT 包含命令路径、命令参数或任何凭据内容。

#### Scenario: 与 echo 服务器完成握手

- **WHEN** 配置指向一个应答 initialize 的 stdio MCP 服务器
- **THEN** 连接建立成功，并返回携带该服务器名的连接句柄

#### Scenario: 二进制不存在时类型化失败

- **WHEN** 配置的命令在系统中不存在
- **THEN** 连接返回 spawn 类别错误，不进入握手，错误文本不含命令路径

#### Scenario: 静默服务器握手超时

- **WHEN** 子进程存在但不应答 initialize 且超时已到
- **THEN** 连接返回超时或握手类别错误，进程随后被回收，不悬挂

#### Scenario: 错误文本不泄漏连接参数

- **WHEN** 连接失败且配置的参数中含令牌样文本
- **THEN** 错误文本只出现服务器名，不出现命令路径与参数内容

### Requirement: 工具列表分页拉全且有页数上限

系统 SHALL 提供 `list_tools`，按 MCP 分页协议逐页拉全工具列表；分页 SHALL 有 64 页上限，
超出上限即返回错误而非继续请求；每个工具 SHALL 投影为自有描述类型（名称、描述、输入
schema），SHALL NOT 向调用方泄漏 rmcp 类型。

#### Scenario: 单页工具列表

- **WHEN** 服务器声明一个工具且无下一页游标
- **THEN** `list_tools` 返回恰一个描述，名称与描述与服务器声明一致

#### Scenario: 下一页游标缺失即停止

- **WHEN** 某页响应不含下一页游标
- **THEN** 拉取在该页结束，不发出额外请求

### Requirement: 工具调用有界且结果原样投影

系统 SHALL 提供 `call_tool`，按名称与 JSON 对象参数调用服务器工具，单次调用 SHALL 有
60 秒超时；服务器标记 `isError` 的结果 SHALL 原样返回（文本与错误标记），由调用方决定
降级；非对象参数 SHALL 返回类型化错误而不发起请求。

#### Scenario: 调用 echo 工具往返

- **WHEN** 以合法对象参数调用服务器声明的工具
- **THEN** 返回服务器文本内容拼接结果，错误标记为 false

#### Scenario: 服务器标记错误的结果原样返回

- **WHEN** 服务器以 `isError=true` 返回文本
- **THEN** `call_tool` 返回该文本且错误标记为 true，不抛异常路径

#### Scenario: 非对象参数拒绝

- **WHEN** 参数不是 JSON 对象（如纯字符串）
- **THEN** 返回类型化错误，不向服务器发起请求

### Requirement: 服务器工具以命名空间注册并按执行类审批

系统 SHALL 把每个已连接服务器的工具以 `mcp.<server>.<tool>` 全名注册进现有工具注册表，
SHALL 把工具调用映射为执行类（Execute）权限动作按当前权限档审批，SHALL 在服务器未连接
或工具不存在时返回安全错误而不执行任何本地操作。

#### Scenario: 注册后的工具对模型可见

- **WHEN** 一个服务器连接成功且其工具已注册
- **THEN** 注册表列出 `mcp.<server>.<tool>` 全名工具，定义含服务器声明的描述与 schema

#### Scenario: 只读权限档下 MCP 调用被拒

- **WHEN** 当前权限档为只读且模型请求调用一个已注册的 MCP 工具
- **THEN** 调用被拒绝，返回权限类错误，不向服务器发起请求

#### Scenario: 连接失败不阻断启动

- **WHEN** 配置的某个服务器启动时连接失败
- **THEN** 应用记录警告并继续启动，其余服务器照常注册，该服务器工具不可用

### Requirement: TUI MCP management SHALL persist stdio server definitions

The TUI SHALL list configured MCP servers without exposing command arguments and install a server definition as disabled. An install payload SHALL accept only `command`, `args`, and `timeout_secs`; a persisted definition SHALL contain `name`, `command`, `args`, `timeout_secs`, and `enabled`. Existing definitions without `enabled` SHALL be treated as enabled.

#### Scenario: Keep legacy server definitions enabled

- **WHEN** a configuration contains a server definition without an enabled field
- **THEN** the server starts using the existing stdio connection flow

#### Scenario: Install a server without starting it

- **GIVEN** management approval is granted and a valid JSON definition is supplied
- **WHEN** the user installs the server
- **THEN** only its name, command, arguments, timeout, and disabled state are persisted; no process starts

#### Scenario: Preserve unrelated configuration and redact status

- **WHEN** a server definition is saved or listed
- **THEN** unrelated JSON settings remain unchanged and status output contains no command arguments

#### Scenario: Reject unsupported install payload fields

- **WHEN** an install definition includes fields outside command, args, or timeout
- **THEN** installation fails without changing the stored configuration or starting a process

### Requirement: TUI MCP installation SHALL write only the active config file

Saving SHALL update only the `mcp_servers` key in the active JSON config file (the default config path or the file passed with `--config`), preserving unrelated settings. If that file does not exist, it SHALL be created containing only `mcp_servers`. Saving SHALL NOT create a second MCP config file and SHALL fail without side effects when no active config path is available.

#### Scenario: Persist only to the active config file

- **WHEN** the default config path or `--config` file is used
- **THEN** the server definition is stored under `mcp_servers` in that file and no separate MCP sidecar file is created

#### Scenario: Create the active config file when absent

- **GIVEN** the active config file path does not exist
- **WHEN** the user installs a server definition
- **THEN** the file is created containing only `mcp_servers` with that definition

#### Scenario: Reject persistence without a config path

- **GIVEN** no active config file path is available
- **WHEN** the user installs a server definition
- **THEN** installation fails before starting a process or writing a file

### Requirement: TUI MCP lifecycle actions SHALL affect one named server

The TUI SHALL start, stop, and reconnect a named server without changing other live connections. A live connection SHALL remain owned while active, including servers that expose no tools. Reconnect SHALL replace the old connection only after the replacement handshake succeeds.

#### Scenario: Start a disabled server

- **GIVEN** a configured server is stopped
- **WHEN** the user starts that server
- **THEN** only that server is connected and its status becomes connected after a successful handshake

#### Scenario: Stop one server

- **GIVEN** two configured servers are connected
- **WHEN** the user stops one server
- **THEN** only that server is disabled and its child process is dropped; the other connection remains active

#### Scenario: Reconnect preserves a working connection on failure

- **GIVEN** a named server is connected
- **WHEN** replacement connection setup fails
- **THEN** the existing connection remains active and the failure does not expose command arguments

### Requirement: TUI MCP changes SHALL use plugin-management approval

Before filesystem or process side effects, MCP management SHALL pass execute-level plugin-management approval. Sensitive environment variables SHALL remain stripped from MCP child processes.

#### Scenario: Deny management before side effects

- **GIVEN** the permission tier or user decision denies management
- **WHEN** the user installs, starts, stops, or reconnects a server
- **THEN** configuration and process state remain unchanged

#### Scenario: Approved management proceeds with a reduced environment

- **GIVEN** the permission tier and user decision allow management
- **WHEN** the user installs, starts, stops, or reconnects a server
- **THEN** only the requested management action proceeds and sensitive environment variables remain absent from the server process
