# Design

## Context

See proposal.md and `specs/tools/spec.md`. ADR-0009 assigns file tools and bash to `dilu-core`; the current workspace has no tool or authorization implementation. ADR-0005 requires fail-closed decisions and keeps application approval separate from the M2 operating-system sandbox.

## Goals / Non-Goals

**Goals:**
- Keep one tool contract and pass workspace and authorization context to each tool.
- 通过一个内部 native 插件注册表注册工具、模型提供方和其他能力；每个插件有唯一 ID 和声明的权限集合。
- 每个工具从自身实现生成模型可用的输入定义，避免模型能看到未注册的工具。
- Confine file access to an opened workspace directory, including against `..` and escaping symbolic links.
- Make the edit anchor stable across runs and reject stale edits before writing.
- Keep web search behind an injected service boundary; never pick a vendor or forward to a fallback implicitly.

**Non-Goals:**
- Treating application approval as an operating-system security boundary.
- Shell static analysis, command allowlists, process sandboxing, or network egress enforcement.
- A default hosted web-search adapter or persistent permission cache.

## Decisions

1. **Authorization is a required input to tool execution.** Each tool declares the action it is about to perform and asks the shared authorization interface before opening a file, starting a process, or calling a search service. Missing, failed, or ambiguous decisions stop the action. The application-permissions change provides the policy; production composition has no permissive default. A direct tool-specific approval implementation was rejected because it would split the single permission source.

2. **Use `cap-std` directory capabilities for file access.** Pin `cap-std` 4.0.3. Open the selected workspace as a directory capability and use only paths relative to it. Its documented API rejects parent traversal and symlinks that escape the directory. This is safer than `canonicalize` followed by ordinary file I/O, which leaves a check/use race; custom `openat` code was rejected because it adds platform-specific unsafe code outside the M2 sandbox crate. This library is path confinement for these tools, not an OS sandbox for shell processes or arbitrary code.

3. **Use SHA-256 for edit anchors.** Pin `sha2` 0.11.3 and hash the exact UTF-8 bytes of each line's text without newline characters. File reads return one-based line numbers and their hashes so the caller can build a valid edit request. An edit requires both the current line number and hash to match. A standard-library hasher was rejected because its output is not a stable cross-version format; a short non-cryptographic hash has weaker collision behavior. File replacement is staged in a sibling temporary file and renamed within the same workspace directory so a failed write does not truncate the original.

4. **Keep shell execution explicit.** Use an explicitly configured Bash executable; if it is unavailable, return a typed error rather than falling back to a different shell language. Keep the canonical workspace path and directory capability together in `ToolContext`; use that path both as the process working directory and in the authorization action. Storing the workspace path separately in `BashTool` was rejected because authorization could describe one workspace while execution uses another. Clear inherited environment variables and pass only explicitly configured safe variables. Every command requires execution authorization; there is no automatic read-only classification. M2 sandboxing remains required for OS-level containment.

6. **使用一个内部 native 插件注册表。** native 插件有稳定的内部标识和声明的权限集合；同一个有序注册表保存工具及其他能力类型，并拒绝空标识或重复标识。工具从同一实例提供模型可用的 `ToolDefinition` 并执行请求，避免模型声明与已注册实现脱节。按能力拆成多个注册表会分裂查找和生命周期管理，因此不采用。M0 不实现动态加载、运行时启停或公开扩展 API。

7. **保持工具契约与服务解耦，并使用 Gemini 原生搜索适配器。** `GeminiWebSearchProvider` 使用调用方提供的模型名和 API key，通过 Gemini Interactions API 的 `google_search` 工具执行搜索。它提取并按 URL 去重引用来源；只有 `WebSearchTool` 通过授权后才会发出请求，且不会自动切换到其他 provider。由于现有 Gemini 凭据可使用 Google 内置搜索，核心工具已有注入接口，因此不另接搜索厂商或网页抓取器。以后其他模型厂商可通过同一接口增加适配器。

## Risks / Trade-offs

- [Risk] File reads and searches buffer complete file contents and all matches; large files or many hits can consume substantial memory. The planned output compression reduces model context but does not bound scan memory; bounded streaming remains necessary before supporting large or untrusted repositories.
- [Risk] Bash uses a pathname for its working directory because the process API does not accept the opened `Dir` handle. If another process moves or replaces the selected workspace path after `ToolContext` opens it, file tools keep using the original directory handle while Bash may start in the replacement directory. Treat concurrent workspace-path replacement as unsupported until a platform-specific handle-based cwd or identity check is added.
- [Risk] Authorized Bash is arbitrary code with the current user's operating-system access; it can read or write outside the workspace and start child processes. Require explicit execution authorization and retain the M2 operating-system sandbox gate for confinement.
- [Risk] Google Search grounding may incur charges. Gemini 3+ currently includes 5,000 searches per month, then charges $14 per 1,000 search requests; one model call may run more than one search. Run it only after explicit tool authorization and show source citations in the result.
- [Risk] The adapter returns cited titles and URLs; it does not expose raw search-result snippets. If Google returns no citations, the tool returns an empty result list.
- [Risk] A host may omit a web-search provider → Return an explicit unavailable error. No secondary service is selected or contacted automatically.
- [Risk] A command can run for an unbounded time → Keep it behind execution authorization; persistent sessions, timeout cancellation, and background jobs remain out of this change.
- [Risk] Capability-based file access does not cover shell-created file access → Do not describe it as a complete sandbox; retain the M2 OS sandbox gate.
- [Risk] An external editor can change a file after its anchor is checked and before atomic replacement → Stage and atomically replace the file; cross-process compare-and-swap is not portable, so concurrent external writes remain a documented conflict risk.

## Migration Plan

没有存储数据或对外 API 变化。依赖通过 workspace 锁文件加入，并用 `cargo deny check` 验证。native 插件描述属于内部接口，随应用版本演进，不构成公开扩展 API。回退时可移除新增工具模块和依赖，不需要迁移用户数据。

## Open Questions

- How will the production composition choose a search-enabled Gemini model and supply its API key? Keep credential acquisition outside the provider adapter and do not persist the key. The current library module exposes the adapter, while application/agent composition remains separate work.
