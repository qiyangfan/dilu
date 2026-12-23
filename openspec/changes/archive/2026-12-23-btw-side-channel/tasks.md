# Tasks

## 1. 测试先行（红）

- [x] 1.1 按 design D5 六条测试写红（runtime 集成 4 条 + tui 单元 2 条），
      红记录见 red-record.md（E0599 方法缺失 + E0425 钩子缺失）。

## 2. runtime 实现

- [x] 2.1 SessionJournal：`append_btw_exchange(question, answer)` 落两条 agent.btw
      记录（parent 接活跃 tip，不改消息面）；`btw_exchanges()` 读面
      （read_all 过滤 agent.btw，追加序配对）。
- [x] 2.2 RuntimeBackend：`ask_btw(question)`（快照 + overlay 视图 → 零工具
      provider.complete → append_btw_exchange）+ `bring_back_btw()`
      （最近一条 → 格式化 → pending_injections push）+
      ConversationBackend trait 默认方法（默认 Err 不支持）与 worker 命令分支。
      （实现说明：零工具直接体现为 `tools: Vec::new()` 的单次 provider 调用，
      无需组装 AgentLoop——一问一答无工具轮，受限 AgentLoop 是多余机制，D1 简化。）

## 3. TUI 接线

- [x] 3.1 Ctrl+B / Ctrl+G 键位、BtwQuestion 角色显示、busy 可用、notice 展示
      （drain_one_response 抽取共用收尾；worker 排队语义复用 fork/export 路径）。

## 4. 验证与收尾

- [x] 4.1 `openspec validate btw-side-channel --strict` 通过。
- [x] 4.2 独立评审（fresh reviewer）：六项核心语义全过，verdict MERGE
      （review-output.md）。
- [x] 4.3 评审返工：P2-1 采纳方案②文档回写（design D3/D4 + proposal 改「恒取最近一条」）、
      P2-2 design D1 实现修订段 + proposal 零工具表述、P3-1 btw 自身失败错误文本修正
      已落码复验（btw 6 passed / clippy 0 error / fmt 绿 / strict validate 通过）；
      P3-2/3/4 记录不拦；ROADMAP M1「btw 旁路提问」已勾稽回写。
      （归档留待收尾统一执行。）
