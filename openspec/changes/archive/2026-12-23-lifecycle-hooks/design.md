# lifecycle-hooks 设计

## D1 事件总线形态：同步直调，不建 channel/线程

内核「廉价发射」= `EventBus::emit(&event)` 同步遍历订阅者切片，无订阅者时是
一次空切片遍历（成本趋零）。不引入 mpsc/线程池：hook 执行本身要阻塞 PreToolUse
判定（deny 必须在工具执行前生效），异步化买不到任何东西。代价是慢 hook 拖慢
回合——用 10 秒硬超时兜住，超时按失败处理，不无限等待。

被否决备选：tokio broadcast channel——引入异步运行时依赖，M0–M2 全仓同步栈，
否决；`Vec<Box<dyn Subscriber>>` 之外再建全局静态总线——测试隔离性差，否决
（总线实例归 `AgentLoop` 持有，测试可注入空总线）。

## D2 事件 schema：本 change 定型 span 缝

```rust
pub struct LifecycleEvent {
    pub kind: EventKind,          // SessionStart | PreToolUse | PostToolUse
    pub tool_name: Option<String>, // Pre/PostToolUse 必填
    pub tool_input_digest: Option<String>, // SHA-256 前缀，不复制 payload
    pub duration_ms: Option<u64>,  // PostToolUse：工具耗时
    pub attempt: Option<u32>,      // 重试计数缝（trace 用，本 change 恒 1）
}
```

span 字段（duration_ms / attempt）随 schema 一次留足（ADR-0016 第 9 条：后补须改
内核结构）。事件不携带完整工具输入输出（不复制 payload；trace 按引用关联）。

## D3 hook 配置：argv 数组，不走 shell

```json
[{"on": "pre_tool_use", "match": "bash", "command": ["/usr/bin/logger", "bash-called"]}]
```

argv 数组直接 exec，无 shell 拼接（CVE-2026-25725 教训：字符串命令是注入面）。
`match` 是工具名前缀过滤（`"bash"` 只匹配 bash；缺省匹配全部）。
stdin 传 JSON 事件（结构化输入，不拼命令行）。

被否决备选：TOML/YAML——serde_json 已在依赖树，JSON 足够；shell 字符串命令——
注入面，直接否决（宪法 Article 2）。

## D4 哈希信任闸：清单锁文件 + 变更即拒

首次加载无 lock 时：算 `.dilu/hooks.json` 的 SHA-256，写 `.dilu/hooks.lock`
（含哈希与记录时间）。已有 lock 时：哈希不一致 → fail closed 拒载全部 hooks，
错误文本指引用户显式确认（`--allow-hooks-change` 重录或删 lock）。
lock 自身不做哈希链（M2 项目信任闸再升级）；hooks 文件加载后以只读句柄持有，
防运行中篡改（同进程内再改文件不影响已加载配置——配置在加载时已解析成结构体，
天然只读）。

测试先行（安全边界，先红后绿）：
- 红：`hooks_load_rejects_changed_config_without_re confirmation`——lock 存在但
  配置已改 → 期望拒载（实现前该测试编译失败/断言失败）。
- 红：`read_only_tier_skips_hook_execution`——ReadOnly 档 hook 不执行。

## D5 deny/allow 语义与审批引擎关系

- 退出码 2 = deny：PreToolUse 拦截，拒绝消息回树（与既有授权拒绝同对外形态：
  `{"error": 文本}`，走 agent 层直拼而非复用 ToolError 枚举），工具不执行。
  这是「扩展只收紧」的收紧通道。
- 退出码 0 = allow：**不产生任何授权效果**——审批引擎照常判定。allow 只是
  「未 deny」的显式记录，为审计流（M2）留「hook 放行」语义。
- 其他退出码 / spawn 失败 / 超时：记录（事件落 trace 缝），不拦截。
- SessionStart / PostToolUse 的 hook 结果不拦截任何东西（无语义点），只记录。

hook 命令按档位闸判定（不走逐条 RunCommand 审批）：ReadOnly 档直接不执行
（fail closed）；其余档放行——deny hook 是 WorkspaceWrite 档唯一的命令级收紧
通道，逐条审批反而废掉该用途；配置注入新命令的路已由信任闸堵住（变更必拒载）。
hook 不递归触发事件（hook 执行不发 Pre/PostToolUse，防环）。

## D6 装配与兼容

- 无 hooks 配置文件 = 总线无订阅者，全部生命周期点零成本跳过（现状行为不变）。
- 配置损坏（非法 JSON / 字段缺失）→ fail closed 拒载 + 明确错误，不静默降级。
- `--allow-hooks-change` CLI 缝：本 change 在 runtime 装配处留显式参数位
  （`HooksConfig::load(workspace, allow_change: bool)`），TUI 旗标接线属
  runtime 组装细节，不在本 change 加 CLI surface（避免扩 M1 契约面）。
