# usage-cost-estimation Specification

## Purpose

定义 Dilu 如何仅依据 provider 回报的 token 与计费条件生成可选费用摘要，区分实际费用与本地估算，并在条件不足时明确显示未知，不把费用冒充账单或修改历史记录。

## Requirements

### Requirement: 费用只基于 provider 回报的计费单元
费用计算 SHALL 只消费 `usage-observability` 的 provider usage 摘要，不重新解析响应、不估算 token，也不直接使用 provider 原生 total 作为计费 token 数。未缓存输入 SHALL 为 `input_tokens - cache_read_tokens - cache_write_tokens`；缓存写入在 TTL 单价不同时 SHALL 用 `cache_write_1h_tokens` 拆分；输出 SHALL 直接使用包含 reasoning 的 `output_tokens`。缓存读、缓存写与 reasoning 子集 SHALL NOT 重复计费。所需 token 字段缺失、无法确定计费拆分或缓存读写/reasoning 子集超过总数时，费用 SHALL 为未知。

#### Scenario: Anthropic 缓存读写与 1 小时写分开计费
- **WHEN** provider 回报包含缓存读、缓存写和 1 小时缓存写子集，且命中模型的对应价格规则
- **THEN** 未缓存输入按总输入扣除缓存读写后计费，缓存读、缓存写与 1 小时写按各自单价计费，不把缓存重复算入普通输入

#### Scenario: 输出已含 reasoning
- **WHEN** provider 回报的 `output_tokens` 已包含 reasoning token（如 OpenAI、DeepSeek）
- **THEN** 只按输出单价对 `output_tokens` 计费一次，不额外累加 reasoning 子集

#### Scenario: 缺少计费所需拆分
- **WHEN** 模型对缓存读写使用不同单价，但本请求缺少缓存拆分字段、缓存写并入输入却未单独回报，或缺少判断分档所需 input
- **THEN** 费用显示未知，不把未知缓存写当作零，也不把全部输入按普通输入价计算

#### Scenario: 原生 total 不含缓存
- **WHEN** provider 原生 total 字段不含缓存而 input 含缓存，且缓存按单独单价计费
- **THEN** 费用使用归一化 input/output 与缓存子集拆分计费，不使用原生 total 代替计费 token 数

#### Scenario: 缺少 provider usage
- **WHEN** 请求没有 provider usage 或 usage 不满足子集不变量
- **THEN** 费用显示未知，不估算 token 也不生成费用

### Requirement: 费用估算区分实际费用与本地估算
系统 SHALL 优先使用 provider 直接回报的官方费用（包括合法的零费用）并标为 provider 实际费用；否则只在精确匹配的厂商价格规则适用于本请求全部计费条件时生成本地估算，并标明估算性质、价格来源、核验日期与币种。本地估算 SHALL NOT 冒称 provider 实际账单。

#### Scenario: Provider 回报实际费用
- **WHEN** provider 响应包含官方费用字段（含明确回报 0）
- **THEN** 费用记录标为 provider 实际费用，保留币种和来源，不再套用本地价格表

#### Scenario: 完整条件下生成本地估算
- **WHEN** 没有 provider 实际费用，但模型精确匹配价格规则、请求全部计费条件已知且所需 token 拆分完整
- **THEN** 系统记录本地估算金额、美元币种、价格来源、核验日期和匹配的计费条件

#### Scenario: 本地估算带估算标签
- **WHEN** 费用金额由本地价格规则计算得到
- **THEN** 记录标为本地估算，不显示为 provider 实际扣费或账单金额

### Requirement: 缺少计费条件或价格时费用保持未知
系统 SHALL 只在会改变本请求价格的条件全部已知时匹配价格规则。任一必要条件未知、价格缺失、条目过期或模型无法精确匹配时，费用 SHALL 显示未知，不得采用默认档位、其他模型价格或普通输入价格代算。

#### Scenario: 缺少计费档位条件
- **WHEN** 请求未提供价格规则所需的缓存 TTL、服务档位、区域或时段条件
- **THEN** 费用显示未知，不按默认档位计价

#### Scenario: 价格缺失或模型无法精确匹配
- **WHEN** 模型是 alias、custom endpoint、未登记条目，或价格条目已过期
- **THEN** 费用显示未知，不借用其他模型或其他档位的价格

#### Scenario: 显式缓存存储时长未知
- **WHEN** 价格规则包含按存储时长计费的显式缓存费用而本请求无法确定存储时长
- **THEN** 费用显示未知，不忽略存储费用只算 token 价格

### Requirement: 分档只按 provider 回报的输入数判断
当价格取决于输入 token 分档时，系统 SHALL 使用 provider 回报的 `input_tokens` 判断档位；input 未知时费用 SHALL 显示未知，不得用本地估算推断档位。

#### Scenario: Provider 输入跨过上下文分档阈值
- **WHEN** provider 回报的总输入超过价格规则声明的阈值
- **THEN** 按规则选择对应档位并记录匹配档位

#### Scenario: 输入数未知
- **WHEN** provider 没有回报 input token 数
- **THEN** 费用显示未知，不猜测所属档位

### Requirement: 费用不包含余额且不修改历史
费用 SHALL 仅表示请求的 token 费用估算或 provider 回报费用；系统 SHALL NOT 用 token 统计推导账号余额、订阅额度或账单。费用 SHALL NOT 回填历史事件或修改会话 journal。

#### Scenario: 用户查看余额或额度
- **WHEN** 用户需要账号余额或订阅额度
- **THEN** 系统不依据 token 费用统计展示余额或额度，并说明需 provider 对应接口或账单

#### Scenario: 旧会话没有费用数据
- **WHEN** 读取启用本能力前的事件或会话
- **THEN** 费用保持未知，不补算或改写旧记录

### Requirement: 费用摘要保持本地且字段向后兼容
费用摘要 SHALL 只包含金额、币种、来源、核验日期与计费条件摘要，不包含 prompt、response、工具参数或凭据。JSONL 新增费用字段 SHALL 为可选并保持版本化兼容；数据 SHALL 只进入现有本地事件、trace 与当前 TUI，不增加网络导出。

#### Scenario: JSONL 增加可选费用字段
- **WHEN** 完成一次可计算费用的请求并写入 JSONL
- **THEN** 既有字段和事件顺序不变，新增费用字段为可选且 `schema_version` 保持 1

#### Scenario: 本地事件不含原文
- **WHEN** 费用摘要写入审计事件或启用后的本地 trace
- **THEN** 摘要只含数值、来源与条件，不含请求、响应、工具参数或凭据原文

#### Scenario: 无外部导出
- **WHEN** 会话产生费用摘要
- **THEN** 数据只留在本地既有事件路径与当前 TUI，不发送到远端服务
