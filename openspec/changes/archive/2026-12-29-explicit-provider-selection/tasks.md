# Tasks

- [x] 1.1 Add a config test proving an absent provider returns a clear `DILU_PROVIDER` error, then implement the typed missing-provider error and remove the runtime Gemini fallback.
- [x] 1.2 Make config fixtures select Gemini explicitly and make `tool-docs` supply an internal provider after stripping user environment settings.
- [x] 1.3 Document required provider selection and supported environment examples in README.
- [x] 1.4 Run focused tests, OpenSpec validation, `make check`, and `git diff --check`.
- [x] 1.5 Rebuild the local binary, expose it as `dilu` through `~/.local/bin`, and configure the user's explicit local provider in zsh.
