# Design

## Context

See `proposal.md` for motivation and `specs/interactive-tui/spec.md` for the behavior contract. The existing approval bridge already sends a request to the TUI and accepts only an approval outcome; this change is limited to the TUI interaction layer. Approval policy and the single authorization decision point remain unchanged (ADR-0016), and interrupting an approval still declines it (ADR-0017).

## Goals / Non-Goals

**Goals:**

- Keep keyboard and mouse actions attached to the currently pending approval.
- Make the selected action visible and make denial the safe initial focus.
- Restore terminal mouse mode on resolution, normal exit, and error exit.

**Non-Goals:**

- Change approval requests, policy evaluation, reviewer behavior, caching, or audit events.
- Add question prompts, mouse hover, or mouse handling outside a pending approval.

## Decisions

1. **Keep selection state in the TUI.** Add a two-value approval focus to `AppState`, initialized to deny whenever a new request arrives. Up and Down switch focus; Enter resolves the focused choice. Existing `y`, `n`, Esc, and interrupt handling continue to resolve through the same approval channel. This keeps the approval gateway and authorization result types unchanged. Extending the gateway or policy layer was rejected because neither owns cursor focus or pointer coordinates.

2. **Use one layout calculation for drawing and hit testing.** The approval area will show both actions with a visible focus marker. The same pure layout helper will calculate action rectangles for rendering and left-click routing, so resize and compact-layout decisions cannot create separate hit-test geometry. A click on an action resolves immediately; a click elsewhere leaves the request pending.

3. **Capture mouse events only while an approval is pending.** The event loop will enable capture when it receives an approval and disable it after resolution. `TerminalSession` will track this mode and disable it during restoration, including its drop fallback. Keeping capture active for the whole TUI was rejected because it would interfere with ordinary terminal text selection when no approval is open.

4. **Keep denial as the keyboard default and hard interrupts ahead of overlays.** A new prompt starts focused on deny. Esc and Ctrl+I decline a pending approval before interrupting a busy turn; neither the approval prompt nor the usage panel can swallow that interrupt. When idle, Esc closes an open usage panel unless an approval is pending.

## Risks / Trade-offs

- [Risk] A very short terminal may not have room for the request and both actions. → Reserve the action row before transcript space and keep the existing compact approval layout; test both standard and compact terminal sizes.
- [Risk] Mouse capture may remain enabled after an error. → Track the mode in `TerminalSession` and attempt to disable it before restoring the other terminal modes, even when an earlier restore step fails.
- [Risk] Rendered action labels and click targets could drift. → Derive both from the same layout helper and cover each target plus an outside click in tests.

## Migration Plan

No persisted data, public API, dependency, or configuration changes. Rollback consists of reverting the TUI-only code and this change; existing approval outcomes and keyboard shortcuts remain compatible throughout.
