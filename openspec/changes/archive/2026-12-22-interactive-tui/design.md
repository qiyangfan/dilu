# Design

## Context

See proposal.md and `specs/interactive-tui/spec.md`. The `dilu` package is currently a library skeleton with no application entry point. ADR-0009 assigns UI composition to `dilu`; ADR-0012 requires synchronous provider work to stay outside the UI event loop. No concrete provider/agent backend is available in this change, so tests use a deterministic fake backend.

## Goals / Non-Goals

**Goals:**

- Keep terminal input and rendering responsive while a backend handles one prompt.
- Keep UI state independent of model protocol types and terminal I/O details.
- Restore raw mode, alternate screen, and cursor visibility on normal return and reported errors.

**Non-Goals:**

- Provide a provider registry, agent loop, streaming output, persistent transcript, message queue, or interruption mechanism.
- Define a public dynamic-plugin ABI or a new configuration format.

## Decisions

1. **Use Ratatui with Crossterm.** Pin `ratatui = 0.30.2` with `default-features = false, features = ["crossterm_0_29"]` and `crossterm = 0.29.0`. The project’s technical plan already selects Ratatui, and these versions support the declared Rust toolchain. Writing terminal escape codes directly was rejected because it would duplicate layout, redraw, and resize handling.
2. **Keep a small application-level backend interface.** `ConversationBackend` accepts one prompt and returns one response or a sanitized failure category. The TUI does not import provider protocol types. This is a Rust trait for in-process composition, not a dynamic plugin API; no concrete implementation is added while provider and agent work remain blocked.
3. **Run backend calls on one worker thread.** A standard-library channel carries prompt commands and completion events. The UI polls terminal events and completion events on its own thread. While busy, the input may be edited but Enter does not submit or queue it. An async runtime was rejected because the backend is synchronous and the change needs only one background call at a time.
4. **Own terminal setup with a restoration guard.** The guard tracks raw mode and alternate-screen entry separately so partial initialization can be unwound. Its explicit `restore` method reports cleanup errors; `Drop` makes a best-effort restoration on early returns.
5. **Test UI state separately from the real terminal.** Pure input/submission transitions use unit tests; rendering uses Ratatui’s in-memory test backend. A fake conversation backend verifies that a slow response does not block UI state changes. Physical terminal restoration is checked by code-path review because automated tests cannot safely own the user’s terminal.

## Risks / Trade-offs

- [Risk] There is no concrete backend or executable entry point yet, so this change can verify the TUI module with a fake backend but cannot provide a real model conversation. → Keep the integration task explicitly blocked until the provider adapter and agent loop exist; do not add a demo backend as a substitute.
- [Risk] A blocking backend call cannot be cancelled. → On Ctrl+Q, drop the result channel and detach the worker so the TUI restores the terminal and returns immediately; the request may keep running in the host process until the backend returns, and its result is discarded. This is not a hard interrupt.
- [Risk] Terminal restoration itself can fail after an OS or terminal error. → Attempt every applicable restoration operation and return the original runtime error while preserving any restoration error in the caller-visible error when no earlier error exists.

## Migration Plan

No persisted data or existing user interface is changed. Add the terminal dependencies to the `dilu` package, expose the TUI entry function for in-process composition, and keep provider wiring for the later agent/application integration. Rollback removes the TUI module and its two dependencies; no session migration is needed.
