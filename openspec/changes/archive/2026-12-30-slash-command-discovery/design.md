# Design

## Context

See `proposal.md` and the spec deltas. The TUI already has session actions, a plugin manager approval path, a read-only skill index, and MCP stdio clients. MCP connections are currently created at startup and skills are read through the model's read tool. The working tree also has an image-input change; slash actions must preserve pending attachments, and btw remains text-only.

## Goals / Non-Goals

**Goals:**

- Keep one localized command catalog and expose only actions the current backend can perform.
- Manage one MCP server at a time without restarting other server processes.
- Persist only MCP server names, commands, arguments, and enabled state; never persist provider credentials through this path.
- Install a local skill safely and invoke it for one model request without changing the append-only session system message.
- Route all configuration writes and external process changes through `ManagePlugins` execute approval and the existing audit path.

**Non-Goals:**

- Remote skill or MCP marketplaces, MCP HTTP/OAuth, sensitive environment forwarding, skill removal, arbitrary shell syntax, and a general command/plugin framework.
- Changing provider settings, approval policy, session lifecycle, or compression behavior.

## Decisions

### 1. Use one command catalog and parse only exact supported forms

Suggestions are localized and filtered by case-insensitive prefix. Submission parses only known command forms; unknown slash text stays an ordinary prompt. Existing busy and backend capability checks are repeated at submission time. `Ctrl+Y` remains the clipboard action; `/copy`, `/lang`, and `/language` are removed from code and docs. Startup language remains `tui.language` / `--lang`, and status bar density remains `tui.status_mode` / `--status`.

An always-visible list would add noise. A typed-prefix menu keeps discovery adjacent to the composer and uses the existing variable-height layout.

### 2. MCP commands mutate one server and retain its connection handle

Commands are `/mcp list`, `/mcp install <name> <json>`, `/mcp start <name>`, `/mcp stop <name>`, and `/mcp reconnect <name>`. Install adds a disabled stdio definition; start enables and connects it. Stop persists disabled state and drops only that connection. Reconnect creates a replacement first and swaps it in only after a successful handshake, preserving the old connection on failure.

The current bridge factory returns tool bridges only. Add a per-server connection owner that retains the child even when the server exposes zero tools; its bridge list is used to rebuild the registry. Rebuild registry entries from the existing RuntimeConfig and retained connection owners after a change, preserving non-MCP plugin enabled states. Existing connections are reused, so unrelated MCP servers are not restarted.

For configuration persistence, update only `mcp_servers` in the active JSON config file while preserving unrelated keys. If the active config file does not exist, create it containing only `mcp_servers`; if no config path is available, fail before starting a process or writing a file. Do not create a second MCP config file. Use atomic replacement, reject symlink targets, and do not echo command arguments in status output. HTTP/OAuth remains out of scope per ADR-0006.

### 3. Reuse the plugin manager's approval and audit path

Before an MCP install/start/stop/reconnect or skill install, call a public AgentLoop authorization wrapper that invokes the existing `plugin_manager` list path. This reuses `ToolAction::ManagePlugins`, the current approval gateway/interceptor, permission tier checks, and audit events rather than creating a second approval implementation. A denied or unavailable approval stops the operation before config writes, filesystem writes, or process changes. Successful mutations invalidate the approval cache.

Read-only list actions do not need an approval. MCP tool calls continue to use the existing execution-class approval.

### 4. Install local skills into the workspace and inject bodies ephemerally

`/skills install <local-path>` accepts a skill directory or its `SKILL.md`, validates the frontmatter and layout, and copies into `.agents/skills/<safe-name>` only if the destination does not exist. Reject symlinks, traversal, depth over 8, more than 128 files or 512 total entries, and more than 4 MiB total content; do not execute install-time code. Refresh the runtime's skill index after install.

`/skill <name> [request]` loads that skill's SKILL.md body and adds it as an ephemeral system instruction to the current model request. The user request remains the ordinary user message in the journal; the skill body is not appended to session history. Tool calls inside a skill still pass through normal approval. This supports immediate direct invocation while preserving the existing one-time system-message snapshot contract.

Remote marketplace installation and skill deletion are omitted. A local copy is sufficient for the requested install flow and has a small, reviewable file boundary.

### 5. Keep slash actions from consuming attachments

Slash actions clear only their command text and preserve pending images. `/btw <question>` rejects pending images and keeps both the text and attachments, matching the image-input contract. `/skill <name> [request]` is a normal model turn: it sends pending images with the request when the selected model supports image input, and leaves the text and attachments in the composer when validation fails. Other slash actions never send or clear pending attachments.

## Risks / Trade-offs

- [Risk] A command may become unavailable after it is suggested → repeat busy, permission, and resource checks at submission time.
- [Risk] Registry rebuilding could stop a server whose handle is not retained → keep one owner per live server until the replacement registry has been installed.
- [Risk] Skill content is untrusted instructions → do not grant it additional permissions; tool actions retain existing approval checks.
- [Risk] Config writes could follow a symlink or clobber unrelated settings → reject symlink targets, update only `mcp_servers`, and atomically replace the original file.

## Migration Plan

The change adds an optional `enabled` field defaulting to true. Existing MCP configurations continue to start as before. When the active config file is absent, MCP installation creates that file with only `mcp_servers`; no second MCP config file is introduced. No session format changes. `/copy`, `/lang`, and `/language` were not released; use Ctrl+Y, `tui.language` / `--lang`, and `tui.status_mode` / `--status` for startup preferences. Rollback removes the new commands and config support without changing stored sessions or skills.
