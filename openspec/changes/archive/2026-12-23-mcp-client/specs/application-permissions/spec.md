# Delta Specification

## ADDED Requirements

### Requirement: MCP tool calls are execution-class actions

The permission system SHALL map a namespaced MCP tool call (`mcp.<server>.<tool>`) to the
execution access class, so it is allowed only at the command-execution tier and denied at
read-only and workspace-write tiers, exactly like shell commands and web searches.

#### Scenario: MCP call denied at read-only tier
- **WHEN** a registered MCP tool call is requested at the read-only tier
- **THEN** the action is denied before any request reaches the MCP server

#### Scenario: MCP call allowed only at command-execution tier
- **WHEN** a registered MCP tool call is requested at the workspace-write tier
- **THEN** the action is denied; at the command-execution tier it is allowed
