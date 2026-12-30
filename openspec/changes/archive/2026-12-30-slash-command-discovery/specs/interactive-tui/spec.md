# Spec Delta

## ADDED Requirements

### Requirement: TUI SHALL offer a keyboard-accessible slash command menu

When the user types `/` at the beginning of the composer, the TUI SHALL show a localized list of currently available slash commands and filter it by the typed command-name prefix. The menu SHALL support arrow-key selection, Tab completion, and Escape dismissal without losing the draft.

#### Scenario: Open and filter the command menu
- **WHEN** the user types `/` and then more command-name characters
- **THEN** the TUI shows matching commands with a short description and hides nonmatching commands

#### Scenario: Select or dismiss a suggestion
- **GIVEN** the command menu is open
- **WHEN** the user moves with Up/Down, presses Tab, or presses Esc
- **THEN** Up/Down changes the selected suggestion, Tab completes it in the composer, and Esc closes the menu while preserving the draft

#### Scenario: Do not open the menu from pasted text
- **WHEN** text beginning with `/` is inserted by paste
- **THEN** the paste does not open or navigate the command menu and does not execute a command

#### Scenario: Preserve an unrecognized slash input
- **WHEN** the user types a slash command prefix with no matching suggestion and submits it
- **THEN** the original text is submitted as an ordinary user message

### Requirement: TUI SHALL expose session, MCP, and skill actions as slash commands

The TUI SHALL expose `/usage`, `/btw <question>`, `/btw back`, `/fork`, `/export`, `/rewind`, `/mcp list`, `/mcp install <name> <json>`, `/mcp start <name>`, `/mcp stop <name>`, `/mcp reconnect <name>`, `/skills list`, `/skills install <local-path>`, and `/skill <name> [request]`. Existing session commands SHALL preserve their established behavior. MCP and skill management SHALL use the backend approval and failure behavior defined by their capabilities.

#### Scenario: Open usage details
- **WHEN** the user submits `/usage`
- **THEN** the TUI opens the existing usage panel without sending a message to the model

#### Scenario: Ask or bring back a btw exchange
- **WHEN** the user submits `/btw <question>` or `/btw back`
- **THEN** the TUI performs the same side-question or explicit bring-back action as the existing keyboard shortcut, including its busy-session behavior

#### Scenario: Use session history actions
- **GIVEN** session actions are supported and the main turn is idle
- **WHEN** the user submits `/fork`, `/export`, or `/rewind`
- **THEN** the TUI performs the matching existing session action without changing its established history semantics

#### Scenario: Respect busy and unavailable session-action gates
- **GIVEN** the main turn is busy or the backend does not support session actions
- **WHEN** the user uses `/fork`, `/export`, or `/rewind`
- **THEN** the TUI does not run an unavailable action, and the menu omits commands that the backend does not support

#### Scenario: Reject a btw question with pending images
- **GIVEN** the composer contains one or more pending image attachments
- **WHEN** the user submits `/btw <question>`
- **THEN** the side question is not sent and the question text and attachments remain in the composer

#### Scenario: List configured MCP servers
- **WHEN** the user submits `/mcp list`
- **THEN** the TUI lists each configured server as connected, stopped, or unavailable without displaying its command arguments

#### Scenario: Install and start an MCP server
- **GIVEN** the user is allowed to manage plugins and submits a valid stdio server definition
- **WHEN** the user submits `/mcp install <name> <json>` and then `/mcp start <name>`
- **THEN** the definition is persisted disabled first, then only that server is started and listed as connected

#### Scenario: Stop or reconnect one MCP server
- **GIVEN** multiple MCP servers are configured
- **WHEN** the user stops or reconnects one named server
- **THEN** only the named server changes process state and all other server processes remain connected

#### Scenario: List and install a local skill
- **WHEN** the user submits `/skills list` or `/skills install <local-path>`
- **THEN** the TUI lists current skill names or installs a validated local skill into the workspace after management approval

#### Scenario: Invoke one skill for one request
- **WHEN** the user submits `/skill <name> [request]`
- **THEN** the skill body is applied only to that model request, normal tool approvals remain active, and the body is not persisted into session history

#### Scenario: Skill invocation carries pending images
- **GIVEN** the composer contains pending image attachments and the selected model supports image input
- **WHEN** the user submits `/skill <name> [request]`
- **THEN** the request includes the text and pending images in attachment order, the draft clears only after the request is accepted, and an unsupported model or invalid attachment leaves the text and attachments in the composer

#### Scenario: Slash actions preserve pending images
- **GIVEN** the composer contains pending image attachments
- **WHEN** the user submits a slash action other than `/btw <question>` or a skill invocation
- **THEN** the action runs without sending or clearing the attachments, and the attachments stay in the composer

#### Scenario: Reject management when approval is denied
- **GIVEN** the active permission tier or user decision denies plugin management
- **WHEN** the user attempts MCP configuration/process changes or skill installation
- **THEN** no configuration, process, or skill files are changed and the TUI reports the denial

### Requirement: TUI SHALL copy the last assistant reply through terminal OSC 52

The TUI SHALL copy the last non-empty assistant reply through the terminal OSC 52 sequence without invoking external commands or persisting copied text. Copy actions SHALL leave the transcript unchanged and report a localized status message on success, missing content, or write failure.

#### Scenario: Copy the last assistant reply with Ctrl+Y
- **GIVEN** the transcript contains at least one non-empty assistant reply
- **WHEN** the user presses `Ctrl+Y`
- **THEN** the last assistant reply is queued for OSC 52 clipboard output, the status confirms the copy, and no backend command is dispatched

#### Scenario: Report copy failure or missing content
- **GIVEN** there is no assistant reply to copy or the terminal rejects the OSC 52 write
- **WHEN** the user presses `Ctrl+Y`
- **THEN** the TUI leaves the transcript unchanged and reports a localized status message without exiting

### Requirement: TUI SHALL select the localized interface language at startup

The TUI SHALL support Chinese and English interface text. It SHALL follow the system language by default and prefer a valid configured `tui.language` or command-line `--lang` value. An invalid explicit value SHALL reject startup. Unknown system languages SHALL use English. Interface-owned text SHALL use the selected language while raw backend text remains unchanged. Language SHALL NOT be changed by slash command during a running session.

#### Scenario: Follow system language by default
- **GIVEN** no explicit `tui.language` or `--lang` value is provided
- **WHEN** the TUI starts with a Chinese or non-Chinese system language
- **THEN** interface text uses Chinese or English respectively, with unknown system languages using English

#### Scenario: Explicit language preference overrides system language
- **GIVEN** the system language is not Chinese and `tui.language` or `--lang` is set to Chinese
- **WHEN** the TUI starts
- **THEN** interface text uses Chinese; an explicit English value overrides a Chinese system language

#### Scenario: Reject unknown language option
- **GIVEN** the command line contains `--lang xx`
- **WHEN** the TUI starts
- **THEN** startup is rejected with a localized usage error and no prompt is submitted

### Requirement: TUI SHALL configure status bar density at startup

The TUI SHALL support status bar density modes `full`, `compact`, and `minimal`, selected by `tui.status_mode` or command-line `--status`, defaulting to `full` when unset. An invalid explicit value SHALL reject startup. `minimal` SHALL show only the current model and context usage; `compact` SHALL hide thinking token counts and exact context usage; `full` SHALL show all status information.

#### Scenario: Default density is full
- **GIVEN** neither `tui.status_mode` nor `--status` is provided
- **WHEN** the TUI starts
- **THEN** the status bar renders in `full` density

#### Scenario: Explicit density overrides the default
- **GIVEN** `tui.status_mode` or `--status` is set to `compact` or `minimal`
- **WHEN** the TUI starts
- **THEN** the status bar renders in the selected density without changing the configured interface language

#### Scenario: Reject unknown density option
- **GIVEN** `tui.status_mode` or `--status` contains an unknown value
- **WHEN** the TUI starts
- **THEN** startup is rejected with a localized usage error and no prompt is submitted

## REMOVED Requirements

### Requirement: TUI SHALL copy text through terminal OSC 52

**Reason**: `/copy` duplicates `Ctrl+Y`; `/copy all` adds a marginal full-transcript clipboard feature. The slash commands were never released.

**Migration**: Press `Ctrl+Y` to copy the last assistant reply.

### Requirement: TUI SHALL localize interface text and allow live language switching

**Reason**: `/lang` and `/language` only changed a process-local setting and duplicated startup configuration.

**Migration**: Set `tui.language` in configuration or pass `--lang zh|en` before starting the TUI.
