# code-mode Tasks

## 1. 测试先行（红）

- [x] 1.1 workspace 锁定 `rquickjs =0.15.0`（feature 最小面）+ `cargo generate-lockfile`
      + `cargo deny check` 通过；
- [x] 1.2 沙箱逃逸负向红：`require`/`import`/宿主符号不可达；门面之外无全局注入；
- [x] 1.3 同一审批引擎红：只读档 call_tool write_file 拒绝且文件未变；未知工具错误 JSON；
- [x] 1.4 四限红：死循环硬超时中断；内存超限；call_tool 次数超限；
- [x] 1.5 渐进披露红：≥12 工具收窄为 catalog+search+code_mode；<12 全量直出；
      tool_search 子串命中返回完整定义（含 schema）；虚拟工具调用特判正确；
- [x] 1.6 config 红：默认 on 注册 code_mode；`DILU_CODE_MODE=off` 不注册且视图 All。

## 2. 实现（绿）

- [x] 2.1 `crates/dilu-core/src/tools/codemode.rs`：CodeModeTool（attach 注册表模式）
      + 四限 + call_tool 门面走 run_authorized；1.2–1.4 转绿；
- [x] 2.2 agent.rs：VisibleTools 视图 + 虚拟工具 tool_catalog/tool_search 定义与特判；
      1.5 转绿；
- [x] 2.3 dilu config.rs / runtime.rs 接线；1.6 转绿；全量 core+app 测试、
      clippy -D warnings、fmt 绿。

## 3. 验证与收尾

- [x] 3.1 `openspec validate code-mode --strict` 通过；
- [x] 3.2 独立评审（fresh reviewer）：逃逸面、授权同一性、熔断完备性、遮蔽契约；
      （review-output.md：BLOCK（P1 生产 attach 缺失）+ P2×4 + P3×4，返工见 3.3）
- [x] 3.3 评审返工（P1 attach 缺失 + P2×4 已修，回归测试入仓）+ 复验；
      开/关对照口径记录（red-record.md）；归档本 change，
      ROADMAP M1「code mode 批量调用沙箱」勾稽回写。
