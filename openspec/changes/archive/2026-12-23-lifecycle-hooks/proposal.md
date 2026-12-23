# lifecycle-hooks 提案：hooks（生命周期）+ 哈希信任闸

## Why

ROADMAP M1 剩余条目（ROADMAP.md:63）：hooks（生命周期）+ 哈希信任闸——统一事件总线的
进程外订阅者（ADR-0016 第 8 条）。当前内核没有任何生命周期事件发射点；hooks 是 L2 扩展阶梯
的标准协议形态，也是 M2 审计流与 trace 订阅者共享的事件总线地基（ADR-0016 第 9 条：先有总线，
审计/trace 只是订阅者）。

安全立场（宪法 Article 2，fail closed）：hooks 是进程外命令执行即攻击面
（Claude Code CVE-2026-25725 教训）。本 change 一次落足：哈希信任 + 配置目录只读保护 +
hook 命令纳入审批面。**扩展只收紧不放宽**：deny 立即生效；allow 仅为降噪建议，
绝不跳过审批引擎。

## What Changes

- 新增内核事件总线（dilu-core）：生命周期点发类型化事件
  （本 change 落地 `SessionStart` / `PreToolUse` / `PostToolUse` 三个生命周期点；
  事件 schema 自带 span 字段——耗时 / 尝试次数，为 trace 订阅者留缝）。
  内核只廉价发射（同步遍历订阅者，无订阅者成本趋零）；持久化与导出归订阅者。
- 新增 hooks 配置面（数据文件，L1）：`.dilu/hooks.json`（项目）+
  `~/.dilu/hooks.json`（用户，显式 opt-in），每条 hook 声明：匹配的事件、
  匹配过滤（工具名前缀）、要执行的命令（argv 数组，不走 shell 拼接）。
- 哈希信任闸：首次加载 hooks 配置时记录 SHA-256 清单（`.dilu/hooks.lock`），
  内容变更即拒载（fail closed），删 lock 重录为唯一确认通道（确认旗标不在本
  change 范围）；配置在启动时一次读入内存（快照语义），运行中篡改不影响已启动
  会话、下次启动必拒载。
- hook 执行按档位闸判定：ReadOnly 档会话 hooks 完全不执行（fail closed）；
  WorkspaceWrite / CommandExecution 档执行（deny hook 是这两个档的核心收紧
  通道，不走逐条 RunCommand 审批——配置本身已受信任闸保护）；
  超时硬上限 10 秒，超时即视为 hook 失败。
- deny/allow 语义：hook 退出码 2 = deny（拦截本次工具调用，类型化错误回树）；
  退出码 0 = allow（仅为降噪建议，审批引擎照常判定）；其他退出码 = 记录不拦截。
  PreToolUse 的 deny 是「扩展只收紧」的唯一合法收紧通道。
- 注册表统一契约：hook 订阅器实现为 native 插件形态挂进
  `PluginRegistry`（ADR-0016：hooks 与插件同一体系），可被 plugin_manager 遮蔽（M1 后续）。

## Non-goals

- 不做 OTLP / JSONL trace 导出（trace 订阅者是独立 change，只共享事件 schema）。
- 不做审计决策事件流（M2 P0，语义不同：审计=安全口径永远在线）。
- 不做插件启停事件、PreCompact 事件（本 change 只落三个生命周期点，缝已留足）。
- 不做 hooks 的远程/网络订阅者；只支持本地命令。
- 不做 M2 的「hooks / 配置 / 技能哈希信任 + 项目信任闸」全量（本 change 只覆盖 hooks
  配置自身的哈希信任；配置/技能/项目级信任闸留 M2）。
- 不新增依赖（SHA-256 用已有 sha2；JSON 用已有 serde_json；进程执行复用 std）。

## Capabilities

### 新增能力域

- `lifecycle-hooks`：事件总线三生命周期点 + hooks 配置 + 哈希信任闸 + deny/allow 语义。

## Impact

- 代码：`dilu-core` 新增 `events.rs`（总线 + 事件类型）与 `hooks.rs`（配置加载 + 信任闸 +
  订阅器执行）；`agent.rs` 在 SessionStart / PreToolUse / PostToolUse 三点调用总线；
  `dilu` runtime 装配 hooks 订阅器。
- spec：`openspec/specs/lifecycle-hooks/spec.md`（归档时生成）。
- 测试先行域：安全边界（哈希信任闸 fail closed）+ 权限判定（ReadOnly 拒执行）——先红后绿。
