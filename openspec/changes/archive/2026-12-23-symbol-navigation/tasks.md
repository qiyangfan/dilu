# symbol-navigation Tasks

## 1. 测试先行（红）

- [x] 1.1 六条测试写红（rg 增强路径并入口径调整见 design 修订），红记录落 red-record.md。

## 2. 实现（绿）

- [x] 2.1 `crates/dilu-core/src/symbol.rs`：grammar 公共映射提取（syntax.rs 复用）、
      find_definition / find_references（同文件 + 纯 Rust 遍历候选 +
      skipped/truncated/candidates 口径；rg 增强移至入口层——cap-std Dir 无系统路径，
      design D6 已否决引入 rg crate，PATH 方案随之撤销）。
- [x] 2.2 两个工具插件（find_definition / find_references，ReadWorkspace）+
      config.rs build_registry 注册 + lib.rs 导出 symbol 模块。

## 3. 验证与收尾

- [x] 3.1 `openspec validate symbol-navigation --strict` 通过。
- [x] 3.2 独立评审（fresh reviewer）：结论「附带说明即可」——8 项核验，只读干净、
      零依赖零 unsafe；P1-1/P2-1/P2-2 必须返工（review-output.md）。
- [x] 3.3 评审返工：P1-1 references 路径增 has_error→Broken→计 skipped（spec 字面
      口径恢复，skipped==1 断言）；P2-1 skipped 三口径统一（无 grammar/破损/读失败
      一律计 skipped，design D2 对齐）；P2-2 rg 撤销回写 proposal/design（D6 补撤销
      理由与翻转条件）+ symbol.rs 注释；P3-1 工具边界 with_message；P3-3 误报面
      写入 design D1；P3-5 红记录如实标注。P3-2/P3-4 留档不改。复验：213 passed /
      clippy 0 / fmt 绿 / strict 通过；归档本 change，ROADMAP M1「符号导航工具」勾稽回写。
