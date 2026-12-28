# Design

## Context

See `proposal.md` for motivation. The current three values are `Option<u32>` token limit, `FoldGateConfig` and `GuardTierConfig`. RuntimeConfig, RuntimeBackend, AgentLoop and ToolContext each consume them; delegation captures them in `InheritedSeams`, then copies them again through the public `SubagentRunSpec`.

## Goals / Non-Goals

**Goals:**

- Give the three values one cloneable domain type in `dilu-core::compression`.
- Use that type as the internal source of truth from runtime setup through ToolContext and child-agent setup.
- Preserve the existing environment parsing, defaults, validation, behavior and public entry points.

**Non-Goals:**

- No change to context compression decisions, tool visibility, persistence, or configuration hot reload.
- No change to the public fields or call signature of `SubagentRunSpec` in this change.

## Decisions

1. **Put `ContextPolicy` in `dilu-core::compression`.** It owns the optional token limit and the two existing compression configurations. This module already defines both policy types, while the policy is consumed by both AgentLoop and ToolContext. Putting it in `dilu/src` would make core depend on the application crate. The simpler alternative—an ad hoc tuple at each call site—keeps the same field-by-field wiring and has no named invariant.

2. **Keep existing setters and accessors as adapters.** `AgentLoop::with_context_token_limit`, `with_fold_gate_config`, `with_guard_tier_config`, and the ToolContext builder/accessors remain available and update/read the corresponding member of `ContextPolicy`. Add one whole-policy path for internal construction. This preserves public callers while making internal wiring one value. Replacing all current methods outright would needlessly break callers.

3. **Keep `SubagentRunSpec` as a compatibility adapter.** Its public shape and `SubagentRunner::run` signature remain unchanged. `run` converts the legacy three fields to a `ContextPolicy` and forwards to a private execution path. Internal DelegateTool synchronous and background flows call that path with the `InheritedSeams` policy, so they no longer populate duplicate compression fields in a public-spec literal. This avoids changing the public contract while removing the repeated internal source. Changing the public struct to hold the new type is deferred to an explicitly authorized API change.

4. **Aggregate after parsing, without changing configuration input.** RuntimeConfig continues validating the existing environment variables and defaults, then stores one `ContextPolicy`; its existing individual accessors remain adapters. RuntimeBackend stores and passes that policy as a unit. No new configuration key is introduced.

## Risks / Trade-offs

- [Compatibility adapter remains public] External callers can continue supplying the existing policy fields through `SubagentRunSpec`; the adapter converts them once, while in-repository delegation uses `ContextPolicy` directly. A future public API change can replace that adapter deliberately.
- [Accidental default drift] Moving defaults could change behavior if values are recreated differently. Keep defaults in `ContextPolicy::default` by delegating to the current `FoldGateConfig` and `GuardTierConfig` defaults; config parsing tests must verify existing values.
- [Incomplete propagation] A path might keep constructing AgentLoop with defaults. Update all production constructors and assert the same custom policy reaches parent, synchronous child and background child paths.

## Migration Plan

1. Add `ContextPolicy` and tests for default/equality/accessors.
2. Migrate RuntimeConfig, RuntimeBackend, AgentLoop, ToolContext and `InheritedSeams`, retaining existing public setters/accessors.
3. Introduce the private child-run request path, leave the public `SubagentRunSpec` wrapper intact, and switch both in-repository delegation paths to the shared policy.
4. Run focused core and runtime tests, then `make check`. If a regression appears, revert the type migration; no stored data or configuration format has changed.

## Open Questions

None.
