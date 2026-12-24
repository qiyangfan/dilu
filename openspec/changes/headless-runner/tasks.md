# 任务

## 1. 命令行入口与提示词读取

- [ ] 1.1 为命令分派、位置参数、stdin、空提示词、格式错误和 session-file 参数优先级补回归测试。
- [ ] 1.2 在现有命令分派中加入 `dilu run`；保持无参数启动进入 TUI，现有 helper、`version`、`update`、`tool-docs` 分支行为不变。
- [ ] 1.3 用标准库解析 `--format text|jsonl`、`--session-file PATH` 和可选提示词；位置参数优先，未提供时从非终端 stdin 读到 EOF；空提示词、未知选项、终端 stdin 缺提示词均以非零状态报告。

## 2. 复用运行时并关闭无人审批等待

- [ ] 2.1 先补 headless approval 接线回归测试，覆盖一条允许路径和一条需人审批的拒绝路径；断言拒绝快速结束、目标工具未执行且审计记录为拒绝。
- [ ] 2.2 让 headless 命令沿用 `RuntimeConfig`、`RuntimeBackend` 和现有 AgentLoop 响应路径，不复制工具、provider、权限、trust、hooks 或 sandbox 装配。
- [ ] 2.3 为 headless AgentLoop 保留现有审批拦截器但不提供交互审批 gateway；TUI 仍保留原 gateway 接线。

## 3. 文本与 JSONL 输出

- [ ] 3.1 先补两种输出格式的契约测试，验证 JSONL 每行可解析、事件顺序、错误退出状态及 stdout/stderr 分离。
- [ ] 3.2 默认将最终回答写到 stdout，把警告和诊断写到 stderr；运行失败以非零状态退出。
- [ ] 3.3 通过现有事件总线输出 `schema_version: 1` 的 JSONL：运行开始、生命周期摘要、成功完成或失败；生命周期事件不得包含原始工具输入/输出。

## 4. 会话路径与使用文档

- [ ] 4.1 先补 session-file 优先级、新建和续用记录的回归测试。
- [ ] 4.2 让 `--session-file PATH` 覆盖 `DILU_SESSION_FILE` 并沿用现有 `SessionJournal` 格式；验证新建和续用记录都保持 append-only 且可再次读取。
- [ ] 4.3 更新 `README.md`，记录 `dilu run` 的位置参数/stdin、输出格式、会话文件示例、无人审批时的拒绝行为，以及并行 worker 使用独立 session path 的限制。

## 5. 收尾验证

- [ ] 5.1 完成实现后运行 `make check`，修复本 change 引入的失败并记录命令结果。
- [ ] 5.2 复核变更 diff 与 JSONL/权限/session 契约；确认没有新增依赖或改动 TUI 默认行为。
