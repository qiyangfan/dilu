# Tasks

## 1. Keyboard approval selection

- [x] 1.1 Add regression tests for deny-by-default focus, Up/Down focus changes, Enter resolution, and existing `y`/`n`/Esc/interrupt behavior; confirm the new selection tests fail before implementation.
- [x] 1.2 Implement visible approval focus and keyboard routing without changing the approval gateway; verify the focused approval tests pass.

## 2. Mouse approval selection

- [x] 2.1 Add shared approval action hit regions and left-click routing; verify approve and deny clicks resolve the matching outcome and outside clicks leave the request pending.
- [x] 2.2 Enable mouse capture only while approval is pending and restore it on resolution and terminal exit; verify compact and standard approval layouts keep both actions visible and run the focused TUI tests.

## 3. Integration verification

- [x] 3.1 Run `make check` after the review fixes; all gates passed, including OpenSpec strict validation (39/39).
- [x] 3.2 Document arrow, Enter, and mouse approval controls in the README (`README.md:46`).
- [x] 3.3 Bound the mouse-test approval-request wait; `cargo test --locked -p dilu tui::tests` passed (49 tests).
- [x] 3.4 Specify and test Escape precedence when approval and usage are both open; `cargo test --locked -p dilu tui::tests` passed (49 tests).
- [x] 3.5 Add regression coverage proving a busy usage panel cannot swallow Esc/Ctrl+I, shows the interrupt hints, and declines pending approval before interrupting; `cargo test --locked -p dilu tui::tests` passed (51 tests).
- [x] 3.6 Document the updated approval controls and interrupt/usage-panel precedence in the README and roadmap.
- [x] 3.7 Run `make check` and `openspec validate --all --strict` after the review fixes; all gates passed (149 `dilu` library tests, 330 `dilu-core` tests, OpenSpec 39/39, no secret leaks or dead links).
