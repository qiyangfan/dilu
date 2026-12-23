# 提案：审批引擎——三级审批 + 授权缓存 + AI 代审（裁判模型）

## Why

M2 要求「三级审批 + 授权缓存；AI 代审；裁判模型」（ROADMAP §M2）。现状：`ApplicationAuthorizer` 只按静态档位
放行/拒绝，写档或执行档下所有命令直接放行，没有「模型代为审一遍」的降噪层；授权缓存（问了并记住）完全缺失，
每次同类操作都重复打扰用户。ADR-0016 决策 8 要求审批引擎是唯一判定点、扩展只收紧不放宽；立项报告明确审批的
定位是「降噪器 + 门卫，绝不当唯一安全边界」——AI 代审必须叠在现有档位与沙箱之上，不能替代。

## What Changes

- 新增 `ApprovalInterceptor`（dilu-core）：插在 hook veto 之后、应用层档位判定之前，对**当档默认会被放行的
  执行类动作**做二次把关。只收紧、不放宽：拦截器无权放行任何被档位拒绝的动作。
- 审批结果三元化（allow / deny / 降级为询问），询问通道经 `ApprovalGateway`（宿主实现：TUI 提问或 hook 回调），
  用户拒绝即 deny，超时即 deny（fail closed，默认 120 秒）。
- 授权缓存（`ApprovalCache`）：用户对某类动作批准后按「命令前缀摘要 + 工作区」键持久化到
  `<workspace>/.dilu/approvals.json`，写档批准覆盖读档、读档不覆盖写档；插件停用或缓存文件损坏时缓存整体失效
  （fail closed）。deny 不入缓存（每次可重新选择）。
- AI 代审（`AiReviewer`）：裁判模型对被拦截的执行类动作给出 allow/deny 建议与理由；建议只影响「是否向用户
  询问」与询问文案，**不得**直接放行或直接拒绝（裁判模型被注入时的最坏结果是打扰用户，不是放权）。裁判模型
  调用走现有 `Provider` 缝（ADR-0006 模型中立），凭据只在 header、端点仅限回环或已放行域（复用 egress 策略）。
- 决策事件流补来源：`approval_cache`、`user_prompt`、`approval_interceptor` 等新 source 进审计（记决策与来源，
  不含命令原文与凭据；拦截器 deny / gateway 缺失补发 denied，账实一致）。
- 测试先行（安全域，宪法 Article 9）：拦截器/缓存/代审的拒绝路径先红后绿。

## Capabilities

### 修改能力域
- `application-permissions`：新增「审批拦截器只收紧」「审批询问 fail closed」「授权缓存生命周期」需求；
  保留全部原有 Requirement 与 Scenario 名。

### 新能力域
- `approval-cache`：授权缓存的键、持久化、失效与读写覆盖语义。

## Impact

- `crates/dilu-core/src/tools.rs`：`ToolContext` 增加 interceptor 缝（默认 None = 行为不变）。
- `crates/dilu-core/src/agent.rs`：hook veto 后插入拦截器调用点。
- `crates/dilu/src/`：宿主组装 `ApprovalGateway`（交互询问）与 `AiReviewer`（Provider 接线），
  `DILU_APPROVAL_MODE` 环境变量（off / ai_review / always_ask，默认 off = 现状）。
- 现有三档语义、MCP/委托/插件执行类映射全部不变；只读档与写档下被档位拒绝的动作路径不变。

## Non-goals

- 不做配置热加载（独立 change，L1 数据文件语义属 ADR-0016 决策 7 配置系统承载）。
- 不做回收站删除与会话回溯文件成对回滚（同批另立 change）。
- 不做「默认不可读全盘」读权限差异化（单列工期）。
- 不让裁判模型替代沙箱或档位判定（ADR-0016：审批是降噪器不是唯一边界；技术附录 P2 定位）。
- 不做静态命令分析免审批白名单（M3 外部插件安装时一并评估）。
