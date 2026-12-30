# Spec Delta

## ADDED Requirements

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

Before filesystem or process side effects, MCP management SHALL pass `ToolAction::ManagePlugins` execute approval. Sensitive environment variables SHALL remain stripped from MCP child processes.

#### Scenario: Deny management before side effects
- **GIVEN** the permission tier or user decision denies management
- **WHEN** the user installs, starts, stops, or reconnects a server
- **THEN** configuration and process state remain unchanged
