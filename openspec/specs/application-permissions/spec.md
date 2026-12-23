# application-permissions Specification

## Purpose

让所有工具动作由同一套应用层权限判定，默认限制在本地只读范围，并且只有明确提升权限后才允许修改文件或向外部执行操作。

## Requirements

### Requirement: Read-only permission permits local inspection only
The system SHALL allow local file reads and file searches at the read-only tier, and SHALL deny file mutations, command execution, and external web searches.

#### Scenario: Read-only access is allowed
- **WHEN** a file read or workspace file search is requested at the read-only tier
- **THEN** the action is allowed

#### Scenario: Mutations and external actions are denied
- **WHEN** a file write, anchored edit, command, or web search is requested at the read-only tier
- **THEN** the action is denied before the tool runs

### Requirement: Workspace-write permission includes read access
The system SHALL allow local inspection and workspace file mutations at the workspace-write tier, while denying command execution and external web searches.

#### Scenario: Workspace changes are allowed
- **WHEN** a file read, file search, file write, or anchored edit is requested at the workspace-write tier
- **THEN** the action is allowed

#### Scenario: Commands and web searches are denied
- **WHEN** a command or web search is requested at the workspace-write tier
- **THEN** the action is denied before the tool runs

### Requirement: Command-execution permission includes lower tiers
The system SHALL allow local inspection, workspace file mutations, command execution, and external web searches at the command-execution tier. When an approval interceptor is configured, an execution-class action that the tier would allow SHALL additionally pass the interceptor, which may only deny or escalate to a user prompt — it SHALL NOT permit any action the tier denies.

#### Scenario: All defined tool actions are allowed
- **WHEN** any defined file, search, or command action is requested at the command-execution tier
- **THEN** the action is allowed

#### Scenario: The default permission is read-only
- **WHEN** the application permission is not explicitly configured
- **THEN** the effective tier is read-only

#### Scenario: Interceptor denies an execution action the tier would allow
- **WHEN** an approval interceptor denies a command action at a tier that would allow it
- **THEN** the action is denied before the tool runs, and the audit event records the interceptor source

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

### Requirement: Approval prompts fail closed

When the approval flow escalates an action to a user prompt, the system SHALL deny the action if the user declines, if the prompt times out, or if no prompt gateway is available; it SHALL never run the action unprompted.

#### Scenario: Prompt gateway missing denies the action
- **WHEN** an action is escalated to a prompt but no gateway is configured (headless run)
- **THEN** the action is denied and the denial is audited

#### Scenario: Declined or timed-out prompt denies the action
- **WHEN** the user declines the prompt or the prompt exceeds the configured timeout
- **THEN** the action is denied before the tool runs

### Requirement: AI reviewer only narrows to a prompt

The AI reviewer SHALL only classify an intercepted execution-class action and SHALL NOT directly allow or deny it; its verdict SHALL only decide whether the user is prompted and with what rationale, and a reviewer failure SHALL fall back to prompting the user.

#### Scenario: Reviewer deny verdict still prompts the user
- **WHEN** the AI reviewer returns a deny verdict for an intercepted action
- **THEN** the user is prompted with the reviewer rationale and the action runs only if the user approves

#### Scenario: Reviewer unavailable falls back to prompting
- **WHEN** the AI reviewer call fails (credential missing, endpoint error, malformed verdict)
- **THEN** the user is prompted and the action runs only if the user approves
