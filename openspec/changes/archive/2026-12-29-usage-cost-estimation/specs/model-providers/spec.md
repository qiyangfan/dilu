# Spec Delta

## ADDED Requirements

### Requirement: Pricing metadata carries billing conditions
模型价格 metadata SHALL 以精确 provider/model 匹配，并记录价格来源、核验日期、币种及会改变价格的计费条件。价格规则 SHALL 区分输入、输出、缓存读取、缓存写入及厂商公布的其他计费项；条件缺失、条目过期或无精确匹配时 SHALL 返回未知，不得套用默认档位或其他模型价格。

#### Scenario: Exact model pricing entry
- **WHEN** 当前 provider/model 精确匹配一条有效的厂商价格 metadata
- **THEN** 查询返回该模型的币种、来源、核验日期、价格规则及其适用条件

#### Scenario: Pricing condition missing
- **WHEN** 价格规则声明某计费条件会改变价格，但请求未提供该条件的实际值
- **THEN** 该规则不可用于本请求，费用相关查询返回未知

#### Scenario: Pricing entry expired or unmatched
- **WHEN** 价格条目已超过核验有效期，或当前模型是 alias、custom endpoint、未登记条目
- **THEN** 价格 metadata 返回未知，不借用其他模型或其他档位的价格
