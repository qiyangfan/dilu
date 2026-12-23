# delta：tools

## MODIFIED Requirements

### Requirement: File tools stay within the selected workspace

The system SHALL provide file read and write actions scoped to the selected workspace and SHALL reject paths that resolve outside it. File reads SHALL additionally reject credential-like paths by default, with no opt-out configuration.

#### Scenario: Authorized workspace file action

- **WHEN** an authorized read or write targets a path within the selected workspace
- **THEN** the tool returns the read content and its line anchors, or reports the completed write

#### Scenario: Read exposes stable edit anchors

- **WHEN** an authorized read returns file content
- **THEN** the result includes one-based line numbers and SHA-256 hashes of the line text without newline characters

#### Scenario: Path escapes the workspace

- **WHEN** a requested path resolves outside the selected workspace, including through a symbolic link
- **THEN** the tool rejects the action without reading or changing the outside path

#### Scenario: File action is not authorized

- **WHEN** authorization does not permit the requested read or write
- **THEN** the tool performs no filesystem operation

#### Scenario: Credential-like file is rejected on read

- **WHEN** a read or edit targets a workspace file whose name matches the credential list (`.env`, `.env.*`, `*.pem`, `*.key`, `id_rsa`, `id_rsa.*`, `id_ed25519`, `id_ed25519.*`, `.netrc`, `.aws/credentials`), case-insensitively
- **THEN** the tool returns a typed error without reading the file, and no content or digest of the file enters the conversation
- **AND** the audit stream records a denied decision with source `credential_policy`, even when the authorization tier itself allowed the action

#### Scenario: Ordinary files are unaffected

- **WHEN** a read or search targets workspace files whose names do not match the credential list (for example `environment.md` or `keymap.rs`)
- **THEN** the tools read and return them as before, with no behavioral change

### Requirement: Search tools return sourced results

The system SHALL provide file search within the selected workspace using a literal, case-sensitive query over UTF-8 text files; it SHALL skip binary files, symbolic links, and credential-like files. Web search SHALL use an explicitly configured service, with each result retaining its source location.

#### Scenario: File search finds matches

- **WHEN** an authorized file search query matches files within the selected workspace
- **THEN** the tool returns matching paths and relevant excerpts

#### Scenario: File search uses literal text matches

- **WHEN** an authorized query is searched in workspace files
- **THEN** the tool returns matching line excerpts for exact-case substring matches and skips binary files and symbolic links

#### Scenario: File search skips unrepresentable paths

- **WHEN** an authorized file search encounters a file or directory name that cannot be represented as UTF-8
- **THEN** it skips that entry and continues searching other entries

#### Scenario: File search skips credential-like files

- **WHEN** an authorized file search traverses files matching the credential list (`.env`, `.env.*`, `*.pem`, `*.key`, `id_rsa`, `id_rsa.*`, `id_ed25519`, `id_ed25519.*`, `.netrc`, `.aws/credentials`)
- **THEN** it neither reads nor reports those files, and continues searching other entries

#### Scenario: Web search service is configured

- **WHEN** an authorized web search is requested and a search service is configured
- **THEN** the tool returns the service's result titles, links, and available excerpts

#### Scenario: Gemini native search returns citations

- **WHEN** an authorized web search is requested with a Gemini Google Search provider configured with a supported model and caller-supplied API key
- **THEN** the provider uses Gemini's native Google Search tool and returns deduplicated citation titles and URLs, with an excerpt only when the service supplies one

#### Scenario: Gemini search credential is not exposed

- **WHEN** the Gemini search provider makes a request or receives an error
- **THEN** it sends the key in the request header and does not include the credential in returned errors

#### Scenario: Web search service is unavailable

- **WHEN** no web search service is configured or the configured service fails
- **THEN** the tool returns a typed error and does not silently send the query to another service

#### Scenario: Search is not authorized

- **WHEN** authorization does not permit a file or web search
- **THEN** the tool returns a typed denial without reading files or sending a network request
