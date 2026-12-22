# Tasks

## 1. Dependencies and UI State

- [x] 1.1 Add exact Ratatui 0.30.2 and Crossterm 0.29.0 dependencies to `dilu`; verify `cargo check -p dilu --locked` and `cargo deny check` accept the locked dependency tree.
- [x] 1.2 Add test-first conversation state and prompt editing; verify accepted prompts are preserved exactly, blank prompts are ignored, and a second Enter while busy sends no request.

## 2. Rendering and Terminal Lifecycle

- [x] 2.1 Render transcript, input, and ready/working/error status; verify visible text and terminal-size changes with Ratatui's in-memory test backend. The original 3-column defect is fixed and pinned by `keeps_the_prompt_ending_visible_in_a_three_column_terminal`: the caret is only appended when the input area has at least 2 content columns, so the prompt ending stays visible.
- [x] 2.2 Add terminal setup, event handling, and a restoration guard; verify normal exit and error returns attempt to restore every terminal mode that was entered.

## 3. Backend Worker

- [x] 3.1 Run the conversation backend on one worker thread; verify with a delayed fake backend that terminal state remains responsive and each prompt produces one ordered response or error.
- [x] 3.2 Expose `run_tui` for in-process application composition; verify `cargo test -p dilu --locked`, `cargo clippy -p dilu --all-targets --locked -- -D warnings`, and `cargo fmt --all -- --check`.

## 4. Integration Gate

- [x] 4.1 Validate the full change with `openspec validate interactive-tui --strict` and an independent review; record all findings and fix any within one rework. Strict validation passed; the 3-column input visibility defect from review was fixed after the user authorized resumed rework (`input_width >= 2` caret rule + regression test).
- [x] 4.2 Connect the TUI to the executable entry point and a real agent/provider backend; verify one real prompt and response end to end. `main.rs` wires `RuntimeBackend` (provider config + session journal) into `run_tui`; the Gemini text smoke session verified one real prompt/response round trip.

## Workflow follow-up

- Run the project-wide `make check` at M0 exit before archiving this change or checking the M0 TUI roadmap item.
- Do not implement the post-snapshot queue, hard-interrupt, or time-travel additions from ADR-0017 in this change.
