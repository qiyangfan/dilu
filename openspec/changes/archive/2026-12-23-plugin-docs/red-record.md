# plugin-docs 红绿记录（测试先行）

## 红（实现前，2026-12-23）

`cargo test -p dilu-core --locked --test docs_gen`（实现 docs_gen 模块前）：

```
error[E0432]: unresolved import `dilu_core::docs_gen`
 --> crates/dilu-core/tests/docs_gen.rs:7:16
error: could not compile `dilu-core` (test "docs_gen") due to 1 previous error
```

## 绿（实现后）

- `generate_tool_docs` + `check_tool_docs`（dilu-core/src/docs_gen.rs）：3 passed
  （运行时定义同源+排序确定性；乱序注册逐字节一致；漂移/缺失条目红且报工具名）。
- CLI 负向验收（真门禁红一次，2026-12-23 实录）：
  - 注入漂移（`docs/tools.md` 中 background_status 描述改 TAMPERED）→
    `dilu tool-docs check` 退出码 1，stderr：
    `dilu: tool docs drifted for 'background_status': regenerate docs/tools.md`
  - 复原后重跑：通过（绿）。
- GATES 接线：`make tool-docs` 绿（cargo run -p dilu --locked -- tool-docs check）。

## 3.1 评审（BLOCK）→ 3.2 返工记录（2026-12-23）

评审 8 项全 PASS，Findings 5 条（P1×1、P2×1、P3×3），verdict BLOCK（仅 F1 阻断归档）：

1. **F1（P1）门禁只活在本地 + 无凭据环境误红**：`build_registry` 强制构建 provider
   （缺 key 即 RegistryBuildError::Provider），CI/GATES 无此门禁。返工：
   `RuntimeConfig::from_env_map_opt(variables, optional_credentials)`（缺 key 置 None
   不报错；真对话路径不变）；`build_registry` 对 `MissingCredential` 降级跳过注册
   provider（provider 不产出 ToolDefinition，多余且要凭据）；GATES 总表登记 #9
   （「明确不装」行迁出）；ci.yml gate 加 tool-docs。复验：`env -u GEMINI_API_KEY
   DILU_CONTEXT_TOOLS=off DILU_CODE_MODE=off dilu tool-docs check` → 绿。
2. **F2（P2）本机环境变量污染门禁**：tool_docs_command 剥离 `DILU_*` 与 `*_API_KEY`
   后再建配置，check/generate 恒看规范默认面。复验：面开关环境下 generate 不污染
   docs/tools.md（check 绿）。
3. **F3（P3）design D5 与 Makefile 顺序不符**：Makefile check 链调整为
   `... secrets tool-docs doclink ...`（tool-docs 在 doclink 之前，与 D5 一致）。
4. **F4（P3）正文漂移定位分支无单测**：补「只改描述、节头不动」用例（read_file
   描述替换），断言报 `drifted for 'read_file'`。
5. **F5（P3）tasks 勾选滞后**：1.1–2.2 已补勾。

返工后：docs_gen 3 passed、dilu 72 passed、clippy/fmt 复验进行中。
