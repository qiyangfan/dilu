# model-providers Delta

## ADDED Requirements

### Requirement: Request body serialization is deterministic

模型请求体的 JSON 序列化 SHALL 逐字节确定：同一请求对象在依赖图不变的前提下重复序列化产出的键序与内容一致。该确定性 SHALL 以显式声明的序列化库特性保证，不得依赖传递依赖的特性统一。

#### Scenario: Repeated serialization is byte-identical
- **WHEN** 同一模型请求对象序列化两次
- **THEN** 两次产出逐字节一致（键序稳定）

#### Scenario: Determinism survives feature unification changes
- **GIVEN** 仓库显式声明序列化确定性特性
- **WHEN** 依赖图中任一依赖增删其自身特性声明
- **THEN** 请求体键序仍稳定（显式声明不被传递特性覆盖）
