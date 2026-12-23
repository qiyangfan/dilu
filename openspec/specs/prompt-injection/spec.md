# prompt-injection Specification

## Purpose

合适时机插入：排队消息在自然边界（工具调用/回合边界）注入主对话，drain-all FIFO；打断不消费排队消息；TUI 双队列对账去重（ADR-0017）。

## Requirements

### Requirement: Queued prompts are injected only at natural boundaries

The agent loop SHALL consume queued prompts only after tool messages of a round are journaled and before the next model request, and SHALL NOT interrupt a model request or tool execution to inject.

#### Scenario: Injection lands at a tool boundary
- **WHEN** a prompt is queued while a multi-round tool turn is in flight
- **THEN** the next model request contains the queued prompt as the last user message, prefixed with `[queued] `, and all tool results of the prior round precede it

#### Scenario: No request is split for injection
- **WHEN** multiple prompts are queued before a boundary is reached
- **THEN** all queued prompts are injected in FIFO order as one user record at that single boundary

### Requirement: Injection is append-only and leaves no residue on interruption

Injected prompts SHALL be journaled as ordinary user records, SHALL remain queued when an interruption fires before the boundary, and SHALL NOT alter any existing record.

#### Scenario: Interrupted turn keeps queued prompts queued
- **WHEN** the user interrupts before the next boundary is reached
- **THEN** the queued prompts are not consumed by the interrupted turn and stay available for the next turn

#### Scenario: The mirror prompt is not re-sent after injection

- **WHEN** the kernel has already consumed a queued prompt at a tool boundary during a turn
- **THEN** the terminal does not deliver the same prompt again as a new turn when the turn ends

#### Scenario: Sessions without the injection handle behave unchanged
- **WHEN** an agent loop is built without an injection queue
- **THEN** request construction and journal contents are identical to the pre-injection behavior
