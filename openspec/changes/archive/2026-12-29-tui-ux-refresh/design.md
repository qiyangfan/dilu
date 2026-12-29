# Design

## Context

See `proposal.md` for motivation. The current TUI already has separate regions, latest-message scrolling, a single-line input, usage details, and state-specific key hints. A pending approval currently shows a generic transcript message even though its request text is available in application state. This change refines how existing pieces share space and signal their meaning; it does not change approval or key handling contracts.

## Goals / Non-Goals

**Goals:**

- Make conversation text the visual focus, with less persistent framing and more consistent spacing.
- Give user, assistant, system, approval, and error content recognizable treatments that remain clear without color.
- Keep the actual pending approval request and its decision keys visible together in a focused area.
- Keep input and actionable status visible while allowing less important hints and usage summaries to yield space on small terminals.

**Non-Goals:**

- A user-selectable theme system, terminal background painting, animation, mouse support, or new key bindings.
- Reformatting model content, adding Markdown/code rendering, or changing transcript/session semantics.

## Decisions

### Use a content-first layout with light separators

Keep the existing header, conversation, composer, and footer responsibilities, but remove the heavy full-area frame as the primary grouping device. Use alignment, modest vertical gaps, and short separators only where they clarify a transition. Keep the transcript left-aligned and let it use available width; avoid a narrow centered column that would waste terminal space.

**Alternative considered:** retain a full bordered transcript and add more color. That would preserve the current visual weight and leave the large empty area as the dominant shape, so it does not solve the reported problem.

### Use a small semantic palette and stable text labels

Use terminal-native named colors for limited emphasis: the existing cyan brand accent for focus and identity, a warning color for pending approval, and an error color for failures. Keep ordinary message bodies on the terminal's default foreground and all empty space on the default background. Pair every state color with a readable label or marker; use bold/dim emphasis sparingly. Avoid bright multi-color palettes, decorative glyphs, and box drawing around every message.

**Alternative considered:** assign a distinct saturated color to each role. That raises visual noise and can become hard to read with user terminal themes; labels plus spacing provide the durable distinction.

### Make the composer the stable action anchor

Keep the composer near the bottom with a clear insertion marker and a short empty-state prompt. Give it one restrained separator or emphasis line rather than a thick frame. Keep the state text close to the actions it affects; show only the most useful hints in the persistent footer and leave detailed usage in the existing usage view.

**Alternative considered:** move all hints into a modal/help screen. That hides common actions and adds navigation, which is outside this visual refresh.

### Present pending approvals as a focused decision area

While an approval is pending, render a distinct block immediately above the composer. Show the safe request text supplied by the approval channel and the existing `y` approve / `n` or `Esc` deny actions together. Keep the request out of the ordinary transcript while it is unresolved; after a decision, retain the existing transcript record of the result. The reviewer rationale remains advisory text and must not appear to make the decision for the user.

Use the existing approval label and warning emphasis, with text carrying the meaning without color. Wrap the request to the available width. When vertical space is limited, give the approval request, its actions, and the input priority over older transcript content, usage details, and secondary hints; keep the latest transcript visible when space permits. Do not add keys or a modal interaction.

**Alternative considered:** leave the approval as a generic transcript line and show only `Approval needed`. That hides the request the user is being asked to approve and makes the decision harder to assess.

### Let layout priorities respond to terminal size

Use this priority order when available rows or columns are limited: current input and cursor, actionable status or approval, latest conversation content, essential state-specific key hints, then usage summary and secondary hints. Reduce padding and omit secondary hints before clipping message text. Keep long input's ending and insertion marker visible, and keep the transcript anchored to its latest content as it is today. Do not add a minimum terminal size that blocks interaction.

**Alternative considered:** preserve fixed region heights and truncate content consistently. This makes small windows look broken and can hide the latest response or active action.

### Verify with the existing render-test approach

Extend the TUI's current deterministic render coverage for representative terminal sizes and states: normal conversation, pending approval with its request text and actions, error, busy footer, narrow terminal, and short terminal. Assert semantic labels and that priority content remains inside the viewport. Avoid snapshot files as the only acceptance signal; layout behavior should remain directly testable.

## Risks / Trade-offs

- [Risk] Less framing may make regions feel less separated → use consistent spacing, role labels, and one restrained composer separator.
- [Risk] ANSI colors vary by terminal theme → use named terminal colors sparingly, preserve default foreground/background, and pair color with text labels.
- [Risk] Compact footers show fewer details on small terminals → retain detailed usage in the existing usage panel and prioritize active controls in the persistent footer.
- [Risk] Very short terminals cannot display every region at once → collapse optional hints and usage first while preserving input, actionable status, and the latest conversation line.
- [Risk] A focused approval area reduces transcript space → let older transcript content yield first and retain the latest content when the terminal has room.

## Migration Plan

No persisted data, configuration, or key bindings change. Apply the visual update in the TUI renderer and keep the existing behavior tests passing; reverting the renderer change restores the previous presentation without a data migration.

## Open Questions

None.
