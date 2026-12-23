## 评审 — `symbol-navigation`（只读评审）

评审范围：openspec/changes/symbol-navigation/{proposal,design,tasks,red-record}.md、specs delta、`crates/dilu-core/src/symbol.rs`、接线（config.rs / syntax.rs / lib.rs）。逐条核验如下（全部行号为当前工作区实测）。

### 逐条核验

**1. 只读保证 — 通过**
- 全链路无写路径：`FindDefinitionTool::execute`（symbol.rs:349-376）与 `FindReferencesTool::execute`（symbol.rs:415-445）→ `run_authorized` → `find_*_in_workspace`（symbol.rs:171-235）→ `read_workspace_file`（symbol.rs:250-256，仅 `open`+`read_to_string`）与 `collect_text_files`（symbol.rs:259-288，仅 `read_dir`/`file_type`）。symbol.rs 中无任何写 API、无 `Command`。
- 授权面：`ToolAction::ReadFile` 属 Read 类（permissions.rs:59-62）；ReadOnly 档放行 Read（permissions.rs:41）→ spec「Read-only tier can query symbols」场景兑现。插件描述符只声明 `ReadWorkspace`（symbol.rs:316-320、382-388）。
- 空 path 语义（symbol.rs:353、420 `hint.clone().unwrap_or_default()`）：授权器 `ApplicationAuthorizer::authorize`（permissions.rs:38-49）只按动作类别判定，完全不读 path 字段，空 `PathBuf` 不影响判定；空 path 也不会流进任何 `workspace.open`（实际读的是候选文件路径）。`dilu-mcp` 无自建授权器（grep 无匹配）。当前无害，见 P3-2。

**2. 降级纪律 — 部分不符，见 P1-1**
- 无 grammar：`SymbolQuery::parse`（symbol.rs:137-140）→ `SymbolError::UnsupportedLanguage`（symbol.rs:22-24），工具层映射 `InvalidInput`（symbol.rs:364）。类型化错误在 `SymbolError` 层成立，算兑现 spec（详见 P3-1）。
- skipped 口径不一致：`parse` 无 `has_error` 检查（对比 syntax.rs:53 的 `SyntaxValidator`），tree-sitter 宽容解析永不失败 → 破损文件静默给出可能错误的结果，**不会**计入 skipped；无 grammar 文件也是静默跳过（symbol.rs:220-222 注释自认），与 design D2「计入 skipped 数」相反；非 UTF-8 文件反而被计入 skipped（symbol.rs:250-256 返回 None → symbol.rs:214-215 `skipped += 1`），但那不是「解析失败」。三个口径互相打架，详见 P1-1 / P2-1。

**3. spec 三 Requirement 勾稽**
- Requirement 1（definition + unsupported language）：同文件命中测试（symbol.rs:459-472）、`.md` 报错测试（symbol.rs:486-493）兑现。
- Requirement 2（references 分类 + 硬上限 + skip 破损文件）：分类（symbol.rs:476-489）、截断 exactly 200 + 标记（symbol.rs:226-229 + 测试 560-578）兑现；「broken file is counted as skipped」场景**实现做不到**（见 P1-1），测试被弱化为 `skipped <= 1`（symbol.rs:552-554）。
- Requirement 3（只读）：见第 1 条，兑现。

**4. SHARED_QUERY 共享 — 可接受，见 P3-4**
- `LazyLock<SymbolQuery>`（symbol.rs:292-293），`Mutex<Parser>` 锁失败映射 `ParseUnavailable`（symbol.rs:141-144）→ 工具层 `Io`。中毒后 LazyLock 永不重建，两工具进程内永久失效；其它工具（SyntaxValidator 独立 Parser，syntax.rs:34）不受影响。资源重复：两个 Parser 实例，内存可忽略，无问题。

**5. definition_in_file 遍历与判定 — 先序正确；误报面已知但建议列举**
- `visit_nodes`（symbol.rs:161-165）：先访问自身再按 `child(0)`+`next_sibling` 递归，标准先序 DFS，正确。「父节点 name 字段」判定（symbol.rs:77-84）经 node-types.json 实证：
  - python `function_definition` 有 required `name: identifier` 字段（tree-sitter-python-0.25.0 node-types.json:1776-1806）✅；
  - rust `scoped_identifier` 也有 `name` 字段（tree-sitter-rust-0.24.2 node-types.json:3459-3467）→ `util::helper()` 的调用处被误判为定义候选（kind=scoped_identifier）；
  - python `keyword_argument` 有 `name` 字段（node-types.json:2094-2105）→ `f(name=x)` 的 `name` 被判为定义（kind=keyword_argument）。
  - red-record.md 已承认 caller.rs 字段命中算候选；D1 已声明同名口径，属已知误报面（P3-3 建议写进文档）。
- 命中后不剪枝继续遍历（symbol.rs:79-81 只是回调空转）——量级小，不改。

**6. 文档回写 — 未完成，见 P2-2**
- tasks.md 2.1 已回写撤销（「PATH 方案随之撤销」）✅；但 proposal.md What Changes 仍写「ripgrep（`rg --json`，PATH 查找）」、design.md D1 仍写「跨文件用 ripgrep 缩候选」、D3 仍写「ripgrep 是 `std::process::Command` 只读子进程」，均未回写；symbol.rs:3 模块注释与 237-238 函数注释还在描述已删除的 rg 路径，与纯 Rust 实现（symbol.rs:239-247）矛盾。

**7. 安全 — 通过**
- 无新依赖：dilu-core Cargo.toml 依赖表未变（cap-std/serde_json/sha2/tree-sitter 系全部既有）；无 `Command::new`（symbol.rs 全文 grep 无）；无 unsafe；不读环境变量；输出只有路径/行列/节点类型名，不回显文件内容，无密钥面。

**8. 性能 — 够 M1，无需过度设计**
- definition 路径 hint 命中即返回，未命中全量扫描但 hint 已从候选剔除（symbol.rs:242 retain）→ 无重复解析；references 单遍扫描含 hint，无双解析。每次查询 O(工作区总字节) 解析，M1 量级可接受；rg 预过滤已随 PATH 方案撤销，换取零进程、零依赖，取舍合理。cap 早停分支（symbol.rs:208-210）在恰好 200 时保守置 `truncated=true`（可能高报「截断」），语义偏诚实，可不动。

### 问题列表

- **P1-1｜spec「破损文件计入 skipped」场景实现做不到**：`SymbolQuery::parse`（symbol.rs:137-149）无 `has_error` 检查，tree-sitter 宽容解析使 `references_in_file` 对破损文件返回 `Ok`，破损文件永远不进 `skipped`（只计读失败/非 UTF-8，symbol.rs:214-215）；spec delta Requirement 2 场景「the broken file is counted as skipped」按字面失败，测试反而弱化成 `skipped <= 1`（symbol.rs:552-554，red-record.md 自认）。归档后该 spec 就是行为权威，冻结一个假契约违反宪法 Article 8。最小修法：`references_in_file` 解析后加 `if tree.root_node().has_error() { return Err(...) }`（新增 `Broken` 变体或复用现有），workspace 循环 `Err(_) => skipped += 1`（symbol.rs:224-225）自动计入——definition 路径保持宽容不动；同时统一 skipped 口径（design D2 要求无 grammar 计入 vs symbol.rs:220-222 静默跳过，二选一写清）。
- **P2-1｜（并入 P1-1 的口径半场）** skipped 的三种语义（design D2「无 grammar 计入」/ design D4「has_error 跳过计入」/ 实现「仅读失败计入」）三者不一致，模型看到的 `skipped` 数字对不上任何一份文档。修 P1-1 时一并对齐 design D2/D4 与 spec 措辞。
- **P2-2｜ripgrep 撤销未回写上游文档**：proposal.md What Changes、design.md D1/D3 仍把 rg PATH 路径当现行方案；symbol.rs:3 与 237-238 注释同病（注释与实际行为冲突，AGENTS.md 明令以实际为准——那注释就该改）。归档前按 tasks.md 3.3 一并返工，design D6 补记撤销理由。
- **P3-1｜`UnsupportedLanguage → InvalidInput` 丢原因**：spec「typed unsupported-language error」在 `SymbolError` 层兑现，但工具边界（symbol.rs:364）不带 message，模型只见 "tool input is invalid"。建议 `ToolError::new(...).with_message(format!("unsupported language: {path}"))`（`with_message` 已存在，tools.rs:116）。
- **P3-2｜空 path 授权是语义 hack**：当前 `ApplicationAuthorizer` 忽略 path（permissions.rs:38-49）所以无害；若未来授权器按路径判定（白名单/单文件授权），`ReadFile { path: "" }` 会误导或失效。长期应加 SearchFiles 型动作或复用既有 `SearchFiles`，本 change 不必动。
- **P3-3｜同名口径误报面建议文档化**：rust `scoped_identifier`（qualified path 调用判成定义）、python `keyword_argument`（kwargs 名判成定义）两个具体节点类型建议写进 design D1，LSP 层兜底前模型能预期噪声。
- **P3-4｜Mutex 中毒无恢复**：`SHARED_QUERY`（symbol.rs:292-293）一旦 poison，两工具进程内永久 `Io`。概率低（FFI panic 面），可选恢复：`lock().unwrap_or_else(|e| e.into_inner())`（Parser 状态自愈无碍解析）。记录即可。
- **P3-5｜red-record.md 数字与纪律记录**：写「七条测试」实为 6 条（列出 6 个名字，symbol.rs tests 也是 6）；D5-5 断言按实现弱化属「实现反推测试」，与测试先行纪律相悖，红记录应如实标注。

### 结论（结论）

**附带说明即可** — 功能正确、只读干净、零依赖零 unsafe、测试与门禁证据齐全（213 passed / clippy 0 / fmt 绿 / validate --strict 过）。

**归档（tasks.md 3.3）前必须完成两件返工**：① P1-1——`has_error` 纳入 skipped 口径并三处对齐（实现/spec/design，最小改动约 5 行）；② P2-2——proposal/design/symbol.rs 注释把 ripgrep 撤销回写一致。P3 各项可随手带上（P3-1 的 with_message 一行）也可留档后续。其余核验项（先序遍历、python/rust name 字段实证、授权链、性能量级、安全面）均通过。

*跳过未查：未实际运行测试（采信任务给定的 213 passed / clippy / fmt / validate 证据）；未逐一核对 js/ts grammar 的 name 字段（python/rust 已实证，js/ts 为标准 grammar 风险低）。风险：若归档前不做 P1-1，spec delta 将固化一个实现做不到的行为承诺。*