# Tasks

## 1. Approval and MCP connection ownership

- [x] 1.1 Add a public AgentLoop wrapper that authorizes management through the existing plugin_manager path, approval gateway/interceptor, and audit event bus; invalidate approval cache after successful mutations.
- [x] 1.2 Add an owned MCP server connection handle that retains a stdio process even when it declares no tools; preserve existing `McpBridge::for_server` callers.
- [x] 1.3 Add enabled state to MCP server config with backward-compatible default `true`; startup skips disabled entries and reports connected, stopped, or unavailable state without printing command arguments.

## 2. Persistent MCP management

- [x] 2.1 Track the loaded active config path; atomically update only `mcp_servers` in that file, creating it with only `mcp_servers` when absent and failing when no path is available; do not create an MCP sidecar file.
- [x] 2.2 Add RuntimeBackend operations to install a disabled server definition, start, stop, and reconnect one server; retain unrelated live connections and rebuild plugin registry without changing their process state.
- [x] 2.3 Make MCP list show configured and connection state; deny management before any config write or process change when approval fails.

## 3. Local skill install and one-turn invocation

- [x] 3.1 Add safe SKILL.md loading and local directory installation with frontmatter validation, symlink/traversal rejection, size limits, and no overwrite.
- [x] 3.2 Add a per-call ephemeral skill instruction to AgentLoop and RuntimeBackend skill invocation; refresh session resource names after a successful install.
- [x] 3.3 Route skill install through plugin management approval and leave denied installs without filesystem changes.

## 4. TUI command discovery and dispatch

- [x] 4.1 Add localized suggestions and parsing for `/mcp list|install|start|stop|reconnect`, `/skills list|install`, and `/skill <name> [request]`; preserve unknown slash text as ordinary input.
- [x] 4.2 Dispatch MCP/skill installation as idle management actions and skill invocation as a normal model turn; preserve image attachments and existing action gates.
- [x] 4.3 Remove `/copy`, `/lang`, and `/language` handlers and suggestions while preserving Ctrl+Y, startup language selection (`tui.language` / `--lang`), and status bar density (`tui.status_mode` / `--status`).
- [x] 4.4 Render management and skill results in the current interface language and keep the composer usable on narrow terminals.

## 5. Specs and user documentation

- [x] 5.1 Update `interactive-tui`, `mcp-client`, `skills-compat`, and `plugin-manager` deltas, including allow/deny and failure scenarios; keep the status bar density requirement in `interactive-tui` when removing the old language-switching requirement.
- [x] 5.2 Update README and competitor research note with commands, security boundaries, and the reasons `/copy` and `/lang` are omitted.

## 6. Review

- [x] 6.1 Reviewed task-related diffs and fixed confirmed defects. Full check passed formatting, workspace Clippy/tests, dependency policy, tool docs, doc links, and CI lint; the workspace-wide secret scan reported `generic-api-key` at unrelated `openspec/changes/add-full-provider-support/design.md:186`, and all-change spec validation found the unrelated empty `openspec/changes/mcp-skill-management/` directory. `slash-command-discovery` passed strict validation.
