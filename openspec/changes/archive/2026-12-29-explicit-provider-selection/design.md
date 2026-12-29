# Design

## Context

`RuntimeConfig::from_env_map` currently treats an absent `DILU_PROVIDER` as `gemini`. The same config path serves `dilu` and `dilu run`, while `dilu tool-docs check` filters all `DILU_*` settings and builds tools without credentials or model calls.

## Goals / Non-Goals

- Goal: make runtime provider selection explicit and fail before TUI startup or model requests when missing.
- Goal: preserve provider-specific model defaults and all explicitly configured behavior.
- Non-goal: add a model picker or persist a new configuration format.

## Decisions

- Add a typed missing-provider config error with an English message naming `DILU_PROVIDER`.
- Require a non-empty `DILU_PROVIDER` in normal config parsing. Keep `gemini-3.5-flash-lite` and `deepseek-chat` defaults only after those providers are explicitly selected.
- Make the tool-docs command insert an explicit internal Gemini selection after filtering user configuration. This is only a deterministic fixture for generating provider-independent tool docs; it does not change runtime provider selection or perform a model request.
- Update config test fixtures to provide a provider explicitly, and add a public-config seam test for the missing-provider error.
- Install the local executable in the user's already-PATHed `~/.local/bin` as `dilu`; put the user's existing Gemini choice in `~/.zshrc` as explicit local configuration, not in project defaults.

## Risks / Trade-offs

- Existing invocations without `DILU_PROVIDER` will now fail clearly instead of choosing Gemini. Users who want Gemini must configure it explicitly.
- A TUI provider picker would be more convenient but is outside this focused change and requires a broader configuration UX decision.

## Migration Plan

1. Add the missing-provider behavior test and update the agent-runtime delta spec.
2. Implement the typed config error and explicit provider requirement; adapt the tool-docs gate and fixtures.
3. Document provider environment setup, run the focused tests and `make check`.
4. Rebuild the local binary, create the `dilu` symlink in `~/.local/bin`, and set `DILU_PROVIDER=gemini` in `~/.zshrc` because this machine already has `GEMINI_API_KEY` available.

## Open Questions

None.
