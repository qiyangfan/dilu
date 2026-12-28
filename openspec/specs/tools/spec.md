# tools Specification

## Purpose

Gives the agent a small set of project tools with clear results and errors, while ensuring that file, process, and network actions cannot run without an explicit authorization decision.

## Requirements

### Requirement: 内置工具通过统一 native 插件注册表注册
系统 SHALL 将每个内置工具注册为共享 native 插件注册表中的条目，并为其声明唯一标识、权限集合和模型可用的输入定义。注册表 SHALL 拒绝空标识或重复标识，且只返回已注册工具的定义。

#### Scenario: 已注册工具定义可用
- **WHEN** 内置工具连同模型可用定义和权限集合一起注册
- **THEN** 注册表按工具唯一标识返回其定义和权限

#### Scenario: 拒绝重复插件标识
- **WHEN** 注册插件时发现注册表中已有相同标识
- **THEN** 注册失败且已有插件仍可使用

#### Scenario: 未注册工具不对模型公布
- **WHEN** 调用方从注册表请求模型可用的工具定义
- **THEN** 返回结果只包含已注册工具

### Requirement: Tool actions require authorization
The system SHALL obtain an explicit authorization decision for each tool action and SHALL reject actions when the decision is missing, denied, or cannot be determined.

#### Scenario: Authorized action runs
- **WHEN** the authorization source explicitly permits a requested action
- **THEN** the tool may perform only the authorized action and returns its structured result

#### Scenario: Missing or denied authorization
- **WHEN** authorization is missing, denied, or indeterminate
- **THEN** the tool returns a typed denial and performs no file, process, or network action

### Requirement: File tools stay within the selected workspace

The system SHALL provide file read and write actions scoped to the selected workspace and SHALL reject paths that resolve outside it. File reads SHALL additionally reject credential-like paths by default, with no opt-out configuration.

#### Scenario: Authorized workspace file action

- **WHEN** an authorized read or write targets a path within the selected workspace
- **THEN** the tool returns the read content and its line anchors, or reports the completed write

#### Scenario: Read exposes stable edit anchors

- **WHEN** an authorized read returns file content
- **THEN** the result includes one-based line numbers and SHA-256 hashes of the line text without newline characters

#### Scenario: Path escapes the workspace

- **WHEN** a requested path resolves outside the selected workspace, including through a symbolic link
- **THEN** the tool rejects the action without reading or changing the outside path

#### Scenario: File action is not authorized

- **WHEN** authorization does not permit the requested read or write
- **THEN** the tool performs no filesystem operation

#### Scenario: Credential-like file is rejected on read

- **WHEN** a read or edit targets a workspace file whose name matches the credential list (`.env`, `.env.*`, `*.pem`, `*.key`, `id_rsa`, `id_rsa.*`, `id_ed25519`, `id_ed25519.*`, `.netrc`, `.aws/credentials`), case-insensitively
- **THEN** the tool returns a typed error without reading the file, and no content or digest of the file enters the conversation
- **AND** the audit stream records a denied decision with source `credential_policy`, even when the authorization tier itself allowed the action

#### Scenario: Ordinary files are unaffected

- **WHEN** a read or search targets workspace files whose names do not match the credential list (for example `environment.md` or `keymap.rs`)
- **THEN** the tools read and return them as before, with no behavioral change

### Requirement: Read pagination for arbitrarily large files

`read_file` SHALL accept optional `offset` (1-based start line, default 1) and
`limit` (max lines per call) parameters and SHALL succeed for files of any size
by returning one window of lines per call. A file exceeding the window SHALL
never cause a whole-call failure: the tool returns the first window with a
cursor instead of an error. Reading must remain streamable (memory bounded by
the window, not the file size).

#### Scenario: Oversized file returns a window instead of failing

- **WHEN** `read_file` targets a workspace file larger than the default window
- **THEN** the tool returns the first window of lines with `total_lines` and a
  non-null `next_offset`, and does not return an error

#### Scenario: Sequential windows cover the whole file

- **WHEN** the model follows `next_offset` repeatedly until it is `null`
- **THEN** the concatenated windows reproduce the file's lines exactly once,
  in order, with no skipped or duplicated line

#### Scenario: Tail window

- **WHEN** `read_file` is called with `offset` equal to `total_lines - 9` on a
  1000-line file
- **THEN** the tool returns exactly the last 10 lines and `next_offset` is
  `null`

#### Scenario: Offset beyond the end self-heals

- **WHEN** `offset` exceeds the current line count (for example after the file
  was truncated)
- **THEN** the tool returns empty content, the real `total_lines`, and
  `next_offset: null` without an error

#### Scenario: Invalid pagination input is rejected

- **WHEN** `offset` or `limit` is 0, negative, fractional, or not an integer
- **THEN** the tool returns `InvalidInput` naming the field, and reads nothing

#### Scenario: Overlong single line is truncated without failing

- **WHEN** a window contains a single line longer than the per-response budget
- **THEN** that line is truncated with a marker, its anchor is `null`, and the
  call still succeeds

#### Scenario: Pagination does not bypass guards

- **WHEN** a read-denied or credential-like path is read with any window
  parameters
- **THEN** the denial behavior is identical to the unpaginated read

#### Scenario: Anchors stay aligned for edits

- **WHEN** the model edits a line inside a returned window using its anchor
- **THEN** the existing anchored-edit semantics apply unchanged (line number is
  the whole-file line number)

### Requirement: Anchored edits reject stale content
The system SHALL apply an edit only when its line location and content hash still match the file, and SHALL leave the file unchanged when the anchor is stale.

#### Scenario: Current anchor matches
- **WHEN** an authorized edit supplies a line location and hash matching the current file content
- **THEN** the requested replacement is applied at that location

#### Scenario: Anchor is stale
- **WHEN** an edit's line location or hash does not match the current file
- **THEN** the tool reports a stale-anchor error and leaves the file unchanged

### Requirement: Bash actions require execution authorization
The system SHALL start a shell command only after explicit execution authorization, using the configured shell in the selected workspace with inherited environment cleared and configured non-sensitive environment passed. Variables with an underscore-delimited name component `KEY`, `SECRET`, or `TOKEN` SHALL be omitted case-insensitively. The tool SHALL return its exit status and captured output or a typed execution error.

#### Scenario: Execution is authorized
- **WHEN** the authorization source permits the exact requested command in the selected workspace
- **THEN** the tool runs it in that workspace and returns its exit status and captured output

#### Scenario: Sensitive environment is not passed
- **WHEN** a configured command environment contains variables whose names include `KEY`, `SECRET`, or `TOKEN` as an underscore-delimited component
- **THEN** the shell does not receive those variables, regardless of name casing

#### Scenario: Execution is not authorized
- **WHEN** execution authorization is missing, denied, or does not cover the requested command
- **THEN** the tool refuses to start a process

### Requirement: Search tools return sourced results

The system SHALL provide file search within the selected workspace using a literal, case-sensitive query over UTF-8 text files; it SHALL skip binary files, symbolic links, and credential-like files. Web search SHALL use an explicitly configured service, with each result retaining its source location.

#### Scenario: File search finds matches

- **WHEN** an authorized file search query matches files within the selected workspace
- **THEN** the tool returns matching paths and relevant excerpts

#### Scenario: File search uses literal text matches

- **WHEN** an authorized query is searched in workspace files
- **THEN** the tool returns matching line excerpts for exact-case substring matches and skips binary files and symbolic links

#### Scenario: File search skips unrepresentable paths

- **WHEN** an authorized file search encounters a file or directory name that cannot be represented as UTF-8
- **THEN** it skips that entry and continues searching other entries

#### Scenario: File search skips credential-like files

- **WHEN** an authorized file search traverses files matching the credential list (`.env`, `.env.*`, `*.pem`, `*.key`, `id_rsa`, `id_rsa.*`, `id_ed25519`, `id_ed25519.*`, `.netrc`, `.aws/credentials`)
- **THEN** it neither reads nor reports those files, and continues searching other entries

#### Scenario: Web search service is configured

- **WHEN** an authorized web search is requested and a search service is configured
- **THEN** the tool returns the service's result titles, links, and available excerpts

#### Scenario: Gemini native search returns citations

- **WHEN** an authorized web search is requested with a Gemini Google Search provider configured with a supported model and caller-supplied API key
- **THEN** the provider uses Gemini's native Google Search tool and returns deduplicated citation titles and URLs, with an excerpt only when the service supplies one

#### Scenario: Gemini search credential is not exposed

- **WHEN** the Gemini search provider makes a request or receives an error
- **THEN** it sends the key in the request header and does not include the credential in returned errors

#### Scenario: Web search service is unavailable

- **WHEN** no web search service is configured or the configured service fails
- **THEN** the tool returns a typed error and does not silently send the query to another service

#### Scenario: Search is not authorized

- **WHEN** authorization does not permit a file or web search
- **THEN** the tool returns a typed denial without reading files or sending a network request

### Requirement: Model-initiated context compression tool

The system SHALL provide a `context_compress` tool that summarizes a message range by message identifiers through the registered summary executor, appends the resulting summary overlay to the journal, and removes the covered messages from the model view while the originals stay readable and searchable. When the summary executor fails or its circuit breaker is open, the tool SHALL return a typed error without appending anything.

#### Scenario: Compress a range and keep originals searchable
- **WHEN** the model calls `context_compress` with a valid message-id range while a summary executor is registered
- **THEN** an overlay covering the range is appended, a later `context_search` still finds text from the covered messages, and `context_status` reports the overlay count increased by one

#### Scenario: Executor failure leaves the view unchanged
- **WHEN** the summary executor returns an error or the failure circuit is open
- **THEN** the tool returns a typed error, no overlay is appended, and the view stays unchanged

### Requirement: Model-initiated context decompression tool

The system SHALL provide a `context_decompress` tool that removes one overlay identified by its zero-based index, restoring the covered messages into the model view.

#### Scenario: Remove an overlay and restore the view
- **WHEN** the model calls `context_decompress` with the index of an existing overlay
- **THEN** that overlay is removed, the covered messages reappear in the view, and the removed overlay is reported

#### Scenario: Unknown overlay index
- **WHEN** the model calls `context_decompress` with an index outside the overlay list
- **THEN** the tool returns a typed not-found error and no overlay is removed

### Requirement: Model-initiated context search tool

The system SHALL provide a `context_search` tool that performs a case-insensitive substring search over all original messages, including messages hidden by overlays, and returns matching message identifiers with snippets.

#### Scenario: Search finds hidden messages
- **WHEN** the model calls `context_search` with a query that only matches text inside a compressed (overlaid) message
- **THEN** the tool returns that message's identifier and a snippet containing the query

#### Scenario: Empty query
- **WHEN** the model calls `context_search` without a non-empty query
- **THEN** the tool returns a typed invalid-input error

### Requirement: Context status tool

The system SHALL provide a `context_status` tool that reports the total message count, the original (uncompressed) message count, the overlay count, and an estimated token size of the current model view.

#### Scenario: Status reflects compression state
- **WHEN** `context_status` is called after one overlay covers two messages
- **THEN** the reported total message count stays the same, the view message count decreases by the covered count, and the overlay count is one

### Requirement: Context tools respect the enable switch

The four context tools SHALL be registered by default and SHALL be omitted when the `DILU_CONTEXT_TOOLS` environment switch is set to `off`. Without a context control handle the tools SHALL return typed errors instead of panicking.

#### Scenario: Switch off removes the tools
- **WHEN** the runtime starts with `DILU_CONTEXT_TOOLS=off`
- **THEN** none of the four context tools appears in the tool list

#### Scenario: Missing handle degrades to a typed error
- **WHEN** a context tool executes without a context control handle
- **THEN** it returns a typed error and the turn continues

### Requirement: Command timeout moves the process to background

The system SHALL accept an optional `timeout_seconds` input (1–600, default 60) on Bash actions. When a configured timeout elapses while the process is still running and a background task table is available, the tool SHALL move the process to that table without killing it and SHALL return the new task identifier. Without a table, the tool SHALL return a typed timeout error.

#### Scenario: Timeout moves the command to background without killing it
- **WHEN** an authorized command exceeds its configured timeout while a background task table is available
- **THEN** the tool leaves the process running, records it in the table under a new task identifier, and returns that identifier with a backgrounded marker instead of killing the process

#### Scenario: Timeout without a background task table
- **WHEN** an authorized command exceeds its configured timeout and no background task table is available
- **THEN** the tool returns a typed timeout error for that call and the process is not left in any table

### Requirement: Background task status is queryable

The system SHALL provide a read-only status tool that lists background tasks or reports one task by identifier, including its running state, exit code once exited, and captured output. The listing SHALL cover both backgrounded commands and background delegate tasks; command and delegate entries SHALL be distinguishable, and a completed delegate entry SHALL expose the delegate's result summary. Querying a status entry SHALL require only read authorization and SHALL not affect the task.

#### Scenario: List background tasks
- **WHEN** the status tool is called without a task identifier
- **THEN** it returns every recorded task with its identifier, command text (prompt digest for delegate entries), running state, and exit code when exited

#### Scenario: One task with captured output
- **WHEN** the status tool is called with an existing command task identifier
- **THEN** it returns that task's command text, running state, exit code when exited, and captured stdout and stderr

#### Scenario: Delegate entries are distinguishable from command entries
- **WHEN** the status tool lists tasks that include both command and delegate entries
- **THEN** each delegate entry is marked with a `kind` field of `"delegate"` and carries the delegated prompt digest in place of command text, while command entries keep their existing shape without a `kind` field

#### Scenario: Completed delegate task report
- **WHEN** the status tool is called with the identifier of a completed background delegate task
- **THEN** it returns that task marked `kind: "delegate"`, not running, with the delegate's result summary

#### Scenario: Unknown task identifier
- **WHEN** the status tool is called with a task identifier that is not recorded
- **THEN** it returns a typed not-found error without creating an entry

#### Scenario: Status query does not need execution authorization
- **WHEN** the authorization tier permits read actions but not command execution
- **THEN** the status tool still answers, and starting a new background command remains denied

### Requirement: context_compress aligns ranges to tool turns

When the requested range boundary falls inside a tool turn, `context_compress` SHALL align the effective range to tool-turn boundaries before summarizing and SHALL report the actual covered message count. When the aligned range conflicts with an existing overlay, the tool SHALL return a typed invalid-input error without appending anything.

#### Scenario: Range crossing a tool turn is aligned before compression
- **WHEN** the model calls `context_compress` with a range whose end splits an assistant tool_calls message from its tool results
- **THEN** the start snaps back to the turn's first message and the end retreats before the turn, the appended overlay covers the aligned range, and the reported covered message count reflects the aligned range

#### Scenario: Aligned range conflicting with an existing overlay
- **WHEN** the aligned range partially overlaps an existing overlay
- **THEN** the tool returns a typed invalid-input error and no overlay is appended
