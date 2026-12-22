# Spec Delta

## Purpose

Gives the agent a small set of project tools with clear results and errors, while ensuring that file, process, and network actions cannot run without an explicit authorization decision.

## ADDED Requirements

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
The system SHALL provide file read and write actions scoped to the selected workspace and SHALL reject paths that resolve outside it.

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
The system SHALL provide file search within the selected workspace using a literal, case-sensitive query over UTF-8 text files; it SHALL skip binary files and symbolic links. Web search SHALL use an explicitly configured service, with each result retaining its source location.

#### Scenario: File search finds matches
- **WHEN** an authorized file search query matches files within the selected workspace
- **THEN** the tool returns matching paths and relevant excerpts

#### Scenario: File search uses literal text matches
- **WHEN** an authorized query is searched in workspace files
- **THEN** the tool returns matching line excerpts for exact-case substring matches and skips binary files and symbolic links

#### Scenario: File search skips unrepresentable paths
- **WHEN** an authorized file search encounters a file or directory name that cannot be represented as UTF-8
- **THEN** it skips that entry and continues searching other entries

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
