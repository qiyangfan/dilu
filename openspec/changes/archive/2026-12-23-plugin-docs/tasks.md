# plugin-docs 任务

- [x] 1.1 红起点（测试先行）：`dilu-core` tests/docs_gen.rs——`generate_tool_docs`
  与 `check_tool_docs`（内存生成 vs 磁盘逐字节）未实现时 E0432/E0599 红，红记录入
  red-record.md；
- [x] 1.2 `docs_gen.rs` 实现：`generate_tool_docs(registry) -> String`（D2 格式与排序）、
  `check_tool_docs(registry, disk_content) -> Result<(), DocsDrift>`（首个漂移工具定位）；
  确定性测试（乱序注册两次生成逐字节一致）绿；
- [x] 1.3 漂移负向验收（红一次）：篡改 tmp 磁盘文档 → check 红（报工具名）→
  复原 → check 绿，记录红绿输出；
- [x] 2.1 `dilu` 子命令：`tool-docs generate` / `tool-docs check`（复用
  build_registry，MCP 关闭态；stderr 英文、非零码语义）；
- [x] 2.2 生成 `docs/tools.md` 入库；Makefile check 链 doclink 前加
  `tool-docs check`；GATES 台账核对（漂移注入红一次证据入 red-record）；
- [x] 3.1 独立评审（reviewer 子代理，只读；BLOCK→F1 门禁登记/凭据解耦返工，见 review-output.md 与 red-record.md）；
- [x] 3.2 评审返工（F1–F5 全修，无凭据/无面开关环境复验绿）+ 复验（workspace 290/0、clippy/fmt 绿）；归档本 change，ROADMAP M1
  「工具文档自动生成强校验门禁」勾稽回写。
