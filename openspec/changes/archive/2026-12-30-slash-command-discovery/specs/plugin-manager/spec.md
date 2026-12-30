# Spec Delta

## ADDED Requirements

### Requirement: TUI resource management SHALL use plugin-manager authorization

TUI MCP configuration writes, MCP process changes, and local skill installation SHALL request `ToolAction::ManagePlugins` with execute permission before side effects. Authorization decisions SHALL use the existing approval audit path. Successful MCP state changes SHALL emit a plugin state event containing the server ID and enabled state, without command arguments.

#### Scenario: Deny a TUI management action

- **GIVEN** the permission tier or approval gateway denies plugin management
- **WHEN** the user attempts an MCP configuration/process change or local skill installation
- **THEN** no configuration, process, or skill files are changed and the denial is audited

#### Scenario: Audit a successful MCP state change

- **GIVEN** plugin management is approved
- **WHEN** the user starts or stops an MCP server
- **THEN** the existing audit stream records the server state change without recording command arguments
