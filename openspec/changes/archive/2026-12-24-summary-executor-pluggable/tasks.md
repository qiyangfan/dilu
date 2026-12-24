# 任务：摘要执行器可插拔与生产接线

## 1. 测试先行（红）

- [x] 1.1 红1：生产 build_registry 无摘要执行器（first_summary_executor() == None）——已证实（build_registry 无任何 register SummaryExecutor 路径，runtime.rs:3549 桩仅在测试模块）。
- [x] 1.2 红2：local 执行器不存在（编译红）：LocalSummaryExecutor、DILU_SUMMARY_EXECUTOR 解析均未实现。

## 2. 实现

- [x] 2.1 dilu-core LocalSummaryExecutor：确定性抽取（D2），含单测（同输入同输出、截断标记、角色边界）。
- [x] 2.2 dilu ProviderSummaryExecutor：mock provider 成功/失败回退路径单测。
- [x] 2.3 config：DILU_SUMMARY_EXECUTOR 三态解析（缺省 provider / local / 非法报错）+ build_registry 注册（缺 key 降级 local 警告）。
- [x] 2.4 runtime 端到端：预算触发压缩时模型视图含 overlay（既有 ContextE2E 测试走 build_context_control，注册表从测试桩供给执行器，链路保持绿）；StubSummaryExecutor 测试路径保留（显式注入桩，非生产路径），生产 build_registry 现已恒注册执行器。

## 3. 验证与收尾

- [x] 3.1 workspace 433 测试全绿 + clippy -D warnings 无告警 + fmt 过（2026-12-24）。
- [x] 3.2 独立评审：无 P0；P1-1 三态测试已补（summary_executor_registry_states）、
      P1-2 降级警告改收集式通道（build_registry_with_warnings，与 MCP 同口径）；
      P2-1 注册序约定已注释、P2-3 补 summary_executor() 访问器、P2-4 design 改字节口径；
      P2-2 提示词拼接记录为后续加固项（与现状一致，不阻断）。strict 过，归档待同批收口。
