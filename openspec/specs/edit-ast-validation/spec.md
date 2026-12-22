# edit-ast-validation Specification

## Purpose

为编辑工具提供写盘前的 tree-sitter 进程内语法校验：按扩展名注册 grammar，命中即解析全文，
检出 ERROR/MISSING 节点则拒绝写盘并保留原文件；无 grammar 的语言放行（ADR-0014 降级纪律），
使破损文件不被留给后续工具链。

## Requirements

### Requirement: Syntax-validate files before write

The system SHALL syntax-validate the final full text of a file with tree-sitter before
`write_file` or `edit_file` persists it; when the parse tree contains an `ERROR` or
`MISSING` node, the write SHALL be rejected with a `SyntaxInvalid` tool error and the
file on disk SHALL remain unchanged.

#### Scenario: Complete Rust file writes normally

- **WHEN** `write_file` targets a `.rs` file with syntactically complete Rust source
- **THEN** the write succeeds and the result matches the pre-validation behavior

#### Scenario: Broken Rust source is rejected

- **WHEN** `write_file` targets a `.rs` file whose content contains a syntax error (e.g. an unclosed bracket)
- **THEN** the write is rejected with a `SyntaxInvalid` error and the original file content is unchanged

#### Scenario: edit_file line replacement that breaks syntax is rejected

- **WHEN** `edit_file` replaces a line in a `.py` file and the resulting full text contains a syntax error
- **THEN** the write is rejected with a `SyntaxInvalid` error and the file keeps its pre-edit content

#### Scenario: Unknown extension passes through

- **WHEN** `write_file` or `edit_file` targets a file with an extension that has no registered grammar (e.g. `.txt`)
- **THEN** behavior is identical to the pre-validation behavior (the write proceeds)

### Requirement: Grammar registry keyed by extension

The system SHALL select the grammar via an extension-to-grammar registry; files whose
extension has no entry SHALL pass through without parsing. The initial registry SHALL
contain: `rs` → Rust, `py` → Python, `js`/`mjs`/`cjs` → JavaScript, `ts` → TypeScript
(`tsx` is excluded from the initial set due to JSX ambiguity).

#### Scenario: Registry hits and misses

- **WHEN** validation is triggered for `main.rs`, `script.py`, `app.ts`, `notes.txt`, and extension-less `Readme`
- **THEN** the first three are parsed for syntax and the last two pass through unparsed

### Requirement: Supply-chain constraints for tree-sitter dependencies

All tree-sitter-related dependencies SHALL be pinned exactly in `Cargo.lock`, SHALL hold
MIT licenses covered by the existing `cargo deny check` allowlist, and SHALL NOT
introduce unpinned or non-allowlisted licenses.

#### Scenario: Supply-chain gate stays green

- **WHEN** `cargo generate-lockfile` runs followed by `cargo deny check`
- **THEN** license and source checks all pass
