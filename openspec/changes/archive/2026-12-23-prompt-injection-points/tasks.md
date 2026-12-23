# Tasks: prompt-injection-points

## 1. core 测试先行（红）

- [x] 1.1 红：`with_pending_injection` / 注入队列不存在，引用编译失败
      （红记录留档 red-record.md）。测试五条（design D5，None 短路由
      「无注入」条兼盖）：工具边界注入、FIFO 合一条记录、无注入请求一致、
      回合前打断不消费、工具轮内打断不消费（轮后判定收尾，评审 F4 补）。

## 2. core 实现

- [x] 2.1 `AgentLoop` 增 `pending_injections: Option<Arc<Mutex<VecDeque<String>>>>`
      + `with_pending_injection`；`respond` 循环工具消息落盘后、打断判定后检查
      并 drain（FIFO 连接为一条 `[queued] ` user 消息）。
- [x] 2.2 `cargo test -p dilu-core --locked` 全绿 + clippy -D warnings + fmt。

## 3. app 接线

- [x] 3.1 RuntimeBackend：装配 AgentLoop 时挂共享队列；TUI busy 提交既入 UI 队列
      也入注入队列（同一句柄）。集成测试：回合中提交的消息在下一轮模型请求可见。
- [x] 3.2 `cargo test -p dilu --locked` + clippy + fmt 全绿。

## 4. 验证与收尾

- [x] 4.1 `openspec validate prompt-injection-points --strict` 通过。
- [x] 4.2 独立评审（自然边界语义 + append-only + 打断交互 + 双队列去重）：review-output.md，初判 BLOCK。
- [x] 4.3 评审返工一轮（F1 去重改判 / F2 勾稽更正 / F3 措辞降格 / F4 补测 / F5 单次 load）；复验与归档见下。
- [ ] 4.4 复验（fresh reviewer 复审 BLOCK 项）通过后归档本 change，ROADMAP M1「合适时机插入」勾稽回写。
