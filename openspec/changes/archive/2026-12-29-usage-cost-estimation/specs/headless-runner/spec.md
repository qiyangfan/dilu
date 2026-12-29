# Spec Delta

## ADDED Requirements

### Requirement: JSONL includes optional cost estimates
`dilu run --format jsonl` SHALL 在可用时于 provider lifecycle 事件增加可选的 `cost_summary`，包含金额、币种、provider 实际费用或本地估算标签、价格来源、核验日期和计费条件摘要。字段保持 `schema_version: 1` 向后兼容；费用未知时 SHALL 省略或不输出伪造数值，且不包含请求或响应原文。

#### Scenario: Emit local cost estimate in JSONL
- **WHEN** 请求无 provider 实际费用但价格规则与计费条件完整，写入 JSONL provider 完成事件
- **THEN** 事件包含可选 `cost_summary`，标为本地估算并带价格来源、核验日期、币种与匹配条件

#### Scenario: Omit or mark unknown cost
- **WHEN** 费用无法可靠计算，写入 JSONL provider 完成事件
- **THEN** 不输出伪造金额或零值，旧字段、事件顺序和 `schema_version: 1` 保持不变
