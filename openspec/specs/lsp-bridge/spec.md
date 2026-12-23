# lsp-bridge Specification

## Purpose

LSP 适配器缝：opt-in 默认关闭（DILU_LSP_SERVER 单变量），独立进程、硬超时 5 秒、崩溃自动降级 AST 层；符号查询带 source 标注透明降级，环境减法不透传密钥（ADR-0014）。

## Requirements

### Requirement: LSP is opt-in and off by default

The LSP bridge SHALL NOT start any language-server process unless explicitly enabled via configuration, and SHALL stay fully functional without one.

#### Scenario: Default configuration starts no server

- **WHEN** the runtime starts with default configuration
- **THEN** no language-server child process is spawned and symbol tools answer from the AST layer

### Requirement: Crashed or missing servers degrade to the AST layer

When the language server is missing, fails to initialize, times out, or crashes, symbol tools SHALL fall back to the AST query path without failing, marking answers with their source layer.

#### Scenario: Killed server falls back without failing the tool

- **WHEN** the language-server process dies mid-session and find_definition runs
- **THEN** the tool succeeds with `source: "ast"` instead of reporting an error

#### Scenario: Missing server binary stays opt-in silent

- **WHEN** LSP is enabled but the configured server binary is not on PATH
- **THEN** the bridge reports unavailable and symbol tools answer from the AST layer

### Requirement: Each request has a hard timeout

Every request to the language server SHALL have a hard timeout after which the bridge reports unavailable instead of blocking.

#### Scenario: Stalled server does not block the tool

- **WHEN** the language server accepts a request but never responds within the timeout
- **THEN** the bridge reports unavailable and the tool answers from the AST layer

### Requirement: Child processes are reclaimed

The bridge SHALL reap exited or killed language-server processes so no zombies remain.

#### Scenario: Crashed server leaves no zombie

- **WHEN** the language-server process crashes
- **THEN** the bridge reaps it and later requests return unavailable immediately
