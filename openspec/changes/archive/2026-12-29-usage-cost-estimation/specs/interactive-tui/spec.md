# Spec Delta

## ADDED Requirements

### Requirement: TUI usage details show cost with provenance
TUI `Ctrl+O` 用量明细 SHALL 在费用可用时显示金额、币种、provider 实际费用或本地估算标签、价格来源、核验日期及关键计费条件；费用未知时 SHALL 显示未知。费用 SHALL NOT 加入常驻底栏，且打开或关闭费用显示不得改变 prompt 或会话记录。

#### Scenario: Show local cost estimate
- **WHEN** 明细面板渲染一条有完整本地费用估算的请求
- **THEN** 显示估算标签、金额与币种、价格来源与匹配条件，不显示成 provider 实际账单

#### Scenario: Show unknown cost
- **WHEN** 请求缺少价格、计费条件、必要 token 或缓存拆分
- **THEN** 明细面板将费用显示为未知，不显示零金额或套用默认档位的结果

#### Scenario: Usage view preserves input state
- **WHEN** 用户打开或关闭含费用明细的用量面板
- **THEN** 当前 prompt、会话记录和底栏状态保持不变
