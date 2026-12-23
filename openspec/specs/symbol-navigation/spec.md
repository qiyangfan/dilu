# symbol-navigation Specification

## Purpose

符号导航工具：definition/references 基于 tree-sitter 符号索引 + 纯 Rust 遍历候选，同名口径查询；skipped/truncated/candidates 透明降级，200 条上限（ADR-0014）。

## Requirements

### Requirement: Definition lookup resolves within the workspace

The symbol tool SHALL locate where an identifier is defined, searching the hinted file first and then other workspace files, and SHALL return workspace-relative paths with one-based positions.

#### Scenario: Same-file definition is found

- **WHEN** find_definition runs for a symbol defined in the hinted file
- **THEN** the result points at the defining line with its kind

#### Scenario: Unsupported language is reported, not guessed

- **WHEN** the target file has no registered grammar
- **THEN** the tool fails with a typed unsupported-language error and parses nothing

### Requirement: Reference lookup classifies occurrences with a hard cap

The symbol tool SHALL list occurrences of the identifier across workspace files, marking definition sites, skipping files it cannot parse, and truncating at 200 results with an explicit flag.

#### Scenario: References include the definition and skip broken files

- **WHEN** find_references runs in a workspace with one unparseable file
- **THEN** parseable files return classified occurrences, the broken file is counted as skipped, and the tool succeeds

#### Scenario: Results beyond the cap are truncated explicitly

- **WHEN** more than 200 occurrences exist
- **THEN** output contains exactly 200 references and a truncation marker

### Requirement: Lookup is read-only

Both symbol tools SHALL require only read authorization and SHALL NOT modify any workspace file.

#### Scenario: Read-only tier can query symbols

- **WHEN** the permission tier is read-only
- **THEN** find_definition and find_references execute without an authorization denial
