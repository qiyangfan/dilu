## ADDED Requirements

### Requirement: Read pagination for arbitrarily large files

`read_file` SHALL accept optional `offset` (1-based start line, default 1) and
`limit` (max lines per call) parameters and SHALL succeed for files of any size
by returning one window of lines per call. A file exceeding the window SHALL
never cause a whole-call failure: the tool returns the first window with a
cursor instead of an error. Reading must remain streamable (memory bounded by
the window, not the file size).

#### Scenario: Oversized file returns a window instead of failing

- **WHEN** `read_file` targets a workspace file larger than the default window
- **THEN** the tool returns the first window of lines with `total_lines` and a
  non-null `next_offset`, and does not return an error

#### Scenario: Sequential windows cover the whole file

- **WHEN** the model follows `next_offset` repeatedly until it is `null`
- **THEN** the concatenated windows reproduce the file's lines exactly once,
  in order, with no skipped or duplicated line

#### Scenario: Tail window

- **WHEN** `read_file` is called with `offset` equal to `total_lines - 9` on a
  1000-line file
- **THEN** the tool returns exactly the last 10 lines and `next_offset` is
  `null`

#### Scenario: Offset beyond the end self-heals

- **WHEN** `offset` exceeds the current line count (for example after the file
  was truncated)
- **THEN** the tool returns empty content, the real `total_lines`, and
  `next_offset: null` without an error

#### Scenario: Invalid pagination input is rejected

- **WHEN** `offset` or `limit` is 0, negative, fractional, or not an integer
- **THEN** the tool returns `InvalidInput` naming the field, and reads nothing

#### Scenario: Overlong single line is truncated without failing

- **WHEN** a window contains a single line longer than the per-response budget
- **THEN** that line is truncated with a marker, its anchor is `null`, and the
  call still succeeds

#### Scenario: Pagination does not bypass guards

- **WHEN** a read-denied or credential-like path is read with any window
  parameters
- **THEN** the denial behavior is identical to the unpaginated read

#### Scenario: Anchors stay aligned for edits

- **WHEN** the model edits a line inside a returned window using its anchor
- **THEN** the existing anchored-edit semantics apply unchanged (line number is
  the whole-file line number)
