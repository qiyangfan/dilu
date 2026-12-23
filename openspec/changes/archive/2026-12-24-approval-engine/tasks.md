# 任务：审批引擎（approval-engine）

## 1. 拦截器缝（dilu-core）

- [x] 1.1 `crates/dilu-core/src/approval.rs`：`ApprovalDecision`（Allow/Deny/Ask）、
      `ApprovalInterceptor` trait（`decide(&ToolAction, tier) -> ApprovalDecision`）、
      `ApprovalGateway` trait（`prompt(&PromptRequest) -> PromptOutcome`，含超时语义）。
- [x] 1.2 `tools.rs`：`ToolContext` 增加 `approval: Option<&dyn ApprovalInterceptor>`（builder 缝，默认 None）；
      `agent.rs` hook veto 之后调用拦截点；Ask 无 gateway 时 Deny。
- [x] 1.3 红测试：拦截器 deny 执行类、gateway 缺失 Ask→Deny（先红后绿，红记录进 red-record.md）。

## 2. 授权缓存（新能力域 approval-cache）

- [x] 2.1 `ApprovalCache`：键 = (action_kind, target_digest 前 16 位)——workspace 隔离靠
      每实例各自 `<workspace>/.dilu/approvals.json` 文件（design D3）——、rank 覆盖、
      持久化、损坏失效。
- [x] 2.2 红测试：读档批准不放行写档；损坏 JSON 全失效；缓存命中免询问（source=approval_cache 审计）。
- [x] 2.3 插件停用清空进程内缓存（接 plugin-manager 遮蔽集变更点）。

## 3. AI 代审（裁判模型）

- [x] 3.1 `AiReviewer`：`Provider::complete` 接线、最小化裁判面（动作类型+摘要）、JSON 裁决解析、
      失败按 deny 建议兜底；建议永不直接 Allow。
- [x] 3.2 红测试：裁判 deny → Ask；裁判调用失败 → Ask；建议 allow 不跳过用户批准。
- [x] 3.3 宿主组装：`DILU_APPROVAL_MODE`（off/ai_review/always_ask，默认 off）、
      `DILU_APPROVAL_TIMEOUT_SECS`、gateway TUI 问答实现。

## 4. 审计与规格

- [x] 4.1 新审计来源 approval_cache / user_prompt / approval_interceptor 进决策事件流（不含命令原文与凭据）；拦截器 deny 与 gateway 缺失路径补发 denied（评审 P2-1 返工）。
- [x] 4.2 specs delta（application-permissions MODIFIED 保留全部场景名 + approval-cache ADDED）。
- [x] 4.3 `openspec validate --strict approval-engine` 通过；独立评审子代理通过后归档 + ROADMAP 回写
      （返工复审 PASS：2 个 P1 修复核实；顺手项已落——插件缝拒绝审计补记 + 端到端断言、
      tasks 2.1 键口径、config.rs 降级注释；复验 184+18+93 全绿、clippy 0 err、fmt 干净、strict valid）。
