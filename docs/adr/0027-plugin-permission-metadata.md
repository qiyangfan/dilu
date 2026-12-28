# ADR-0027：插件权限声明面降级为声明性元数据，授权判定锚定动作面

- 状态：已接受（2026-12-27）
- 推翻：ADR-0016 决策 4 中「审批引擎按每个插件声明的权限面放行」的接线方向
- 依据：全仓结构性评审发现 `PluginPermission` 声明面自 M0 起零消费（授权唯一实现在 `ApplicationAuthorizer::authorize` 的 `ToolAction × AccessClass × PermissionTier`，评审 C4 逐行核实）；「单一事实源」收敛（1756b97）进一步把授权锚死在动作面。

## 决策

`PluginDescriptor.permissions` 保留，定性为**声明性元数据**：供诊断展示与文档对账，不参与授权判定。授权判定的唯一事实源是动作面（`Tool::action` → `ToolAction` → `AccessClass` × `PermissionTier`，`run_authorized` 单次判定）。声明字段的真实性靠插件自查与测试断言维护（如 `background_status` 补声明 `ReadWorkspace`）。

## 理由

- 接线（授权叠加声明面校验）是对外行为收紧：声明与实际能力可能不一致的插件会被拒绝执行——属行为契约变更，openspec 流程要求先立规格再落地；评审期核对现役插件声明与动作面，`background_status` 声明为空即会被误拒。
- 宪法 Article 6（子代理权限只减不增）已由工具白名单（`SubagentProfile.allowed_tools` ∩ 父有效面）承载，声明面接线无增量安全价值。
- 接线需要 ToolContext → registry 穿线，破坏「授权单次判定」收敛（2026-12-27 结构收敛A）。

## 被否决的备选

- **授权叠加声明面校验**（原决策 4 方向）：见理由——契约变更 + 无增量价值 + 穿线成本。

## 翻转触发条件

- 出现「按声明面授权」的真实需求（如第三方插件声明与实现可被宿主独立审计的可信分发场景）→ 重新接线，先立 spec 与逐插件声明核对。

## 后果

- `plugin_manager list` / `PluginStatus` 不透出 permissions（维持现状）；声明字段注释明示非授权依据。
- 声明错误不再有行为后果，只能靠 review/测试兜底——文档声明 vs 行为漂移风险自担。
