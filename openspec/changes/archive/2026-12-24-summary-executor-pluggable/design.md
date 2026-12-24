# 设计：摘要执行器可插拔与生产接线

## D1 兜底执行器内嵌，Fallback 语义不动

ProviderSummaryExecutor 内部持 `local: LocalSummaryExecutor`：provider
`complete()` 失败（网络/凭据/限流）→ 直接用本地抽取式结果返回 Ok。理由：
SummaryFallback 的三次熔断语义已归档且被会话层依赖（circuit_open 进视图），
在其下再加一层「回退目标」会改变熔断口径；把回退做在执行器内部，Fallback
看到的仍是「一个执行器」，熔断只在 provider+local 都失败时才推进——最坏
情况退化为纯本地摘要，压缩链路不断。

被否决备选：给 SummaryFallback 加 secondary executor 字段——改已归档契约
面（FallbackView 字段、熔断推进条件），迁移成本高且无行为增益。

## D2 本地执行器确定性抽取

按序取每条消息前 N 字节（user/assistant 全取边界 200 字节 + tool 取前
120 字节，utf8_preview 保证字符边界；中文实文每字 3 字节，实际保留字符
数相应更少——按字节口径而非字符，评审 P2-4 确认），加 `[truncated]` 标记
与消息计数头。无 hash 无随机：同输入同
输出，测试可精确断言。不做语义压缩——那是 provider 执行器的职责；本地
执行器的存在意义是「模型不可用时压缩链路仍然闭合」。

## D3 配置默认 provider、降级 local + 警告

`DILU_SUMMARY_EXECUTOR` 缺省 = provider（有模型就该智能摘要，历史桩行为
只是测试脚手架）。构建 registry 时 provider 不可用（缺 key——仅
optional_credentials 路径可能发生）→ 降级 local 并输出警告（与 Windows
沙箱降级告警同型）。显式 `local` 不碰 provider；非法值报错停启（fail
closed，DILU_APPROVAL_MODE 同型）。

## D4 测试先行（压缩域，先红后绿）

红：生产 `build_registry` 无执行器（first_summary_executor() == None）；
DILU_SUMMARY_EXECUTOR=local 时桩仍被注册（现无 local 实现，编译即红）。
绿：local 执行器同输入同输出、含截断标记；provider 执行器成功路径用
mock provider 断言提示词含原文边界；失败路径回退本地不返回 Err；
build_registry 三态（缺省+key、缺 key 降级、非法值报错）；端到端：预算
触发压缩时模型视图含 overlay 且原始记录可读（既有契约回归）。

## D5 凭据与安全

provider 摘要请求复用主对话 provider 通道（凭据只在请求头、响应上限
16 MiB、loopback 外端点白名单既有口径），不新增网络面；摘要文本进会话
overlay，属既有 overlay 契约，无新持久化格式。
