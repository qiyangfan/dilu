# usage-observability Specification

## Purpose

定义 Dilu 如何记录、归一化、汇总并解释每次模型请求的 provider token、缓存、上下文窗口、耗时与速率数据，让用户和脚本能区分厂商回报与未知值。

## Requirements

### Requirement: 用量数值只采用 provider 回报
模型回合的 usage SHALL 只使用 provider 报告的值；provider 没有返回 usage 或缺少某个数值时，该值 SHALL 保持未知，不得用本地字符或字节估算代替，也不得记成零。逐请求明细 SHALL 对缺少 usage 的请求显示未知；该请求 SHALL NOT 进入 token 累计。

#### Scenario: Provider 回报完整用量
- **WHEN** provider 返回 input、output 等 usage 数值
- **THEN** 该回合保留 provider 数值并按统一口径归一化，不改用本地估算

#### Scenario: Provider 缺少某个字段
- **WHEN** provider 的 usage 中没有某项可选明细（如缓存写或 reasoning）
- **THEN** 该明细保持未知，不从文本或本地 token 估算推断，也不填零

#### Scenario: Provider 没有返回 usage
- **WHEN** 请求成功但 provider 没有返回 usage 对象
- **THEN** 该请求在明细中显示用量未知，不生成估算数值，不计入 token 累计

### Requirement: 归一化 token 口径包含子集且总数不重复计数
系统 SHALL 将 usage 归一化为包含子集的总数口径：`input_tokens` SHALL 是包含缓存读写的全部 prompt 输入；`output_tokens` SHALL 是包含 thinking/reasoning 的全部计费输出。`cache_read_tokens`、`cache_write_tokens`、`cache_write_1h_tokens` 与 `reasoning_tokens` SHALL 作为可选子集保存。单次请求总 token 数 SHALL 为 `input_tokens + output_tokens`（两者均已知时），子集 SHALL NOT 再次累加进总数。适配器 SHALL 按各 provider 协议把原生字段换算成该口径；provider 原生 total 字段是否含缓存随厂商而异，SHALL NOT 直接充当归一化总数。

#### Scenario: Anthropic 原生输入不含缓存
- **WHEN** Anthropic 响应同时返回 base input、缓存读与缓存写
- **THEN** 归一化 input 为三者之和，缓存读写作为子集单独保留，总 token 不再额外加缓存

#### Scenario: 全缓存命中且原生未缓存输入为零
- **WHEN** provider 回报未缓存输入为 0、缓存读大于 0，且协议要求把缓存读计入总输入
- **THEN** 归一化 input 仍包含缓存读并大于 0，请求保留且总数按 input + output 计算，缓存比例可算为 100%

#### Scenario: 原生 total 与归一化口径不一致
- **WHEN** provider 原生 total 字段不含缓存，而按本口径归一化后的 input 含缓存
- **THEN** 忽略原生 total 作为总数来源，归一化总数取 input + output，不把缓存补加第二次也不丢弃请求

#### Scenario: Gemini 单独回报思考 token
- **WHEN** Gemini 响应返回 candidates token 与 `thoughtsTokenCount`
- **THEN** 归一化 output 包含两者之和，reasoning 子集记录 `thoughtsTokenCount`，总数只加 output 一次

#### Scenario: 顶层输出已包含 reasoning 明细
- **WHEN** provider 的顶层 output 已包含 reasoning/thinking 明细（如 OpenAI `output_tokens` 含 `reasoning_tokens`、DeepSeek `completion_tokens` 含 `reasoning_tokens`）
- **THEN** 归一化 output 只取顶层值一次，明细作为子集保留，不额外累加

### Requirement: 归一化校验拒绝非法数值且不损坏累计
适配器 SHALL 保证 `cache_read_tokens + cache_write_tokens <= input_tokens`、`cache_write_1h_tokens <= cache_write_tokens`、`reasoning_tokens <= output_tokens`。usage 数值 SHALL 为非负整数且不超出实现可表示范围；负数、非整数、溢出或不满足子集不变量时，该 usage SHALL 按协议错误处理，不截断、不饱和，也不生成看似合理的成功用量摘要。累计加法发生溢出时，累计值 SHALL 标为未知或错误，不得回绕或饱和成一个看似有效的总数。

#### Scenario: 子集超过总数
- **WHEN** provider 返回的缓存读写之和超过 input，或 reasoning 超过 output
- **THEN** 该 usage 按协议错误处理，不截断、不生成看似合理的成功用量摘要

#### Scenario: 数值非法或累计溢出
- **WHEN** provider 返回负数、非整数或超出可表示范围的 token，或累计相加超出范围
- **THEN** 该 usage 按协议错误处理，累计标为未知或错误，不回绕、不饱和、不截断成看似有效的数字

### Requirement: 缓存统计只依据 provider 回报
缓存读取数、写入数和 1 小时写入数 SHALL 只使用 provider 明确回报的值；协议明确把缺省字段定义为零时适配器可记为零，否则缺失保持未知。缓存读取比例 SHALL 按 `cache_read_tokens / input_tokens` 计算，仅在缓存读取数与已知非零总输入都存在时输出，范围 0.0–1.0；显式零 SHALL 显示为零。

#### Scenario: Provider 回报缓存读写
- **WHEN** provider 回报缓存读取数或缓存写入数
- **THEN** 对应明细按 provider 值显示，读取比例使用归一化总输入 token 作分母

#### Scenario: Provider 未回报缓存字段
- **WHEN** provider 没有回报某个缓存字段且协议没有缺省为零的保证
- **THEN** 该字段和无法计算的比例显示未知，不从文本或本地 token 估算推断

#### Scenario: Provider 明确回报零命中
- **WHEN** provider 的缓存读取字段存在且值为零
- **THEN** 缓存读取显示零，且在总输入 token 非零时读取比例显示 0%

#### Scenario: 缓存写并入输入但未单独回报
- **WHEN** provider 回报的总输入包含缓存写，但协议未提供且未保证 `cache_write_tokens` 字段
- **THEN** 缓存写保持未知而不是零，总输入与总数仍有效且不从输入中臆测扣除；依赖该拆分的下游结果保持未知

### Requirement: 模型上下文上限只取精确匹配的厂商资料
上下文上限及其来源 SHALL 来自当前 provider 与 model 精确匹配的厂商模型资料，并标明三种口径之一：`input_only`（仅输入）、`input_output_total`（输入输出共享）或 `unspecified`（厂商未说明）。没有可靠匹配时 SHALL 显示未知；本地压缩守护阈值 SHALL NOT 作为模型上下文上限。请求输入占窗口比例 SHALL 为 `input_tokens / 上下文上限`，且仅在 scope 为 `input_only` 时计算；比例可超过 1.0，且 SHALL NOT 被截顶。该比例 SHALL 只称为最近请求输入占用，不得描述为当前上下文占用或剩余上下文；不可比口径 SHALL 显示上限与口径，比例显示未知。

#### Scenario: 当前模型有厂商上限
- **WHEN** 当前 provider/model 有精确匹配的厂商上下文上限且 scope 为 `input_only`
- **THEN** 显示该上限和最近请求输入占上限比例，并标明这不包含本次输出或当前会话上下文占用

#### Scenario: 当前模型没有可靠上限
- **WHEN** 厂商资料没有当前 provider/model 的可靠上限
- **THEN** 上限和比例显示未知，即使配置了 `DILU_CONTEXT_TOKEN_LIMIT`

#### Scenario: 请求输入超过厂商上限
- **WHEN** 可比较的请求输入 token 数超过厂商公布的上限
- **THEN** 显示实际比例且大于 1.0，不截顶成 100%

#### Scenario: 上限口径为输入输出合计
- **WHEN** 厂商明确公布上限由输入与输出共享（如 Gemini 4 的 1,048,576 token 窗口）
- **THEN** 上限照常显示并标 `input_output_total` 口径，比例显示未知，不用 input/合计上限冒充占用率

#### Scenario: 厂商未说明上限口径
- **WHEN** 厂商只公布 context window 数值但未说明是否含输出（如 OpenAI 官方 model catalog）
- **THEN** 上限照常显示并标 `unspecified` 口径，比例显示未知，不靠经验猜成仅输入或输入输出合计

#### Scenario: 本地守护阈值已设置
- **WHEN** 会话配置了 `DILU_CONTEXT_TOKEN_LIMIT`
- **THEN** 该值仍只控制本地压缩守护，不会被标作厂商上下文窗口

### Requirement: 请求时长和输出速率标明计时口径
系统 SHALL 用单调时钟记录请求发出到完整响应结束的耗时。用归一化 `output_tokens` 除以该耗时得到的速率 SHALL 标为整次请求平均输出速率，不得标为生成 TPS；输出未知或耗时为零时速率 SHALL 显示未知。本地没有首 token 与生成阶段时间戳时，TTFT 和生成 TPS SHALL 显示未知。

#### Scenario: 完整请求成功
- **WHEN** provider 请求成功结束且 output token 数已知
- **THEN** 显示请求耗时，并在耗时非零时显示带“整次请求平均”口径的输出速率

#### Scenario: 请求耗时为零或输出数未知
- **WHEN** 耗时无法形成非零分母或 output token 数未知
- **THEN** 平均输出速率显示未知，不显示无穷大或伪造值

#### Scenario: 没有 streaming 时间戳
- **WHEN** provider 只提供完整响应而没有首 token 与生成阶段时间戳
- **THEN** TTFT 和生成 TPS 显示未知，不以整次请求耗时冒充

### Requirement: 每次 provider 调用单独计量
每次成功返回的 provider 调用 SHALL 各自形成一条用量摘要并计数一次，包括工具续步、成功重试、压缩/摘要调用和子代理调用；同一回合的多次调用 SHALL NOT 合并后只取最后一次或取平均。失败或中止的 provider 调用因当前错误契约不携带 usage，不进入本能力统计。

#### Scenario: 一个回合多次 provider 调用
- **WHEN** 同一回合因工具续步、成功重试或压缩摘要触发多次 provider 请求且各自回报 usage
- **THEN** 每次请求分别保留一条明细并各计一次，累计为各次已回报值之和，不互相覆盖

#### Scenario: 子代理与辅助请求回报 usage
- **WHEN** 子代理、摘要或压缩请求由 provider 执行并回报 usage
- **THEN** 每次调用各计一次并以 provider/model 区分，不遗漏也不与主回合合并

### Requirement: 本次运行保留逐请求和累计统计
系统 SHALL 在当前进程内保留本次运行完成的 provider 请求明细，并只汇总有 provider 回报的用量字段。累计 SHALL 标明是“已回报用量汇总”；未回报 usage 的请求 SHALL 显示未知但不计入累计，不补零。累计 SHALL NOT 改写会话 journal 或创建独立用量数据库。

#### Scenario: 查看本次运行统计
- **WHEN** 本次运行已完成一个或多个 provider 请求
- **THEN** 明细按完成顺序列出请求模型和可用计量，累计值只覆盖本次运行中已回报的用量

#### Scenario: 部分请求缺少 usage
- **WHEN** 本次运行中有的请求成功返回用量、有的没有返回
- **THEN** 明细对缺少者显示未知，累计只汇总已回报的数值并标明范围，不把缺少者按零计入

#### Scenario: 进程重新启动
- **WHEN** Dilu 启动新进程
- **THEN** 新的内存累计从空状态开始，不伪称包含此前进程的用量

### Requirement: 统计事件保持摘要且只在本地
用量事件 SHALL 只包含 provider/model 标识、数值、窗口口径与时间指标，不包含 prompt、response、工具参数或凭据。统计 SHALL 沿现有本地事件路径提供；本能力 SHALL NOT 增加网络导出或默认遥测。

#### Scenario: 记录 provider 回合
- **WHEN** 完成一次模型请求并发出用量事件
- **THEN** 本地消费者能读取摘要数值和窗口口径，且事件不含请求或响应原文

#### Scenario: 外部导出未获显式启用
- **WHEN** 会话产生任意用量统计
- **THEN** 统计只进入现有本地事件与当前 TUI，不发送到远端服务
