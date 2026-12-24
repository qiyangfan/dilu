# 提案：读权限差异化——读禁区策略（read-zones）

## Why

ROADMAP §M2 条目「默认不可读全盘」读权限差异化（ADR-0005 §18 单列工期）。
行业集体失守点是「写管得严、读基本不管」（技术附录 §安全与协议二.2）。

现状：文件读已经收在 workspace 内（cap-std `Dir` 句柄层保证越界路径无法表达），
凭据形态路径默认拒读（secret-path-hygiene）。缺口：

1. `.dilu/` 保留区（memory 原文、trust.json、audit 账面、回收站 payload、
   rollback 快照）可被 `read_file` / `search_files` 直接读——这些区域各有专用
   通道（memory 三工具）或属于机制内部数据，通用读路径绕过它们的守护语义
   （记忆行数上限、审计防篡改口径）。
2. 读权限三档只有「动作类别」维度，没有路径维度：无法表达「本项目这个目录
   谁都不许读」（企业场景： LICENSE 之外的第三方审计材料、本地凭据暂存目录等）。
3. 凭据清单是硬编码，项目内的额外读禁区没有任何配置口。

## What Changes

- 新增读禁区策略（dilu-core）：默认拒绝清单在凭据形态清单之外追加
  `.dilu/**`（保留区整段；记忆照走 memory_read 专用通道）。策略匹配纯路径
  形态（分段 glob：`**` 跨段、`*` 段内、大小写不敏感），不做内容嗅探。
- 项目级扩展口：`<workspace>/.dilu/read-policy.json`
  `{"additional_denied": ["glob", ...]}`，只做并集追加；默认清单与凭据清单
  不可配置移除（宪法 Article 2 fail closed、Article 3 默认减法只增不减）。
  文件 mtime 变更即时生效（与 approvals.json 同口径）；损坏/非法 pattern =
  该会话所有通用文件读与搜索全部拒绝并给确定性错误文本（指明文件与原因）。
- 执行点：`read_file` 与 `search_files`。读单文件被拒返回确定性错误并记审计
  事件（复用 `authorization_decision` kind，source=read_policy，与
  `credential_denial` 同型字段）；搜索逐文件
  跳过（与凭据条目同口径，不回显命中名），结果计数如实标注跳过数。
- Non-goals：不做 workspace 外读（现状即不可能，cap-std 句柄保证）；不做
  内容嗅探（维持纯路径形态口径）；不动 memory_* / audit / 会话记录读取等
  专用通道（它们各有 spec）；不做按档位差异的读禁区（禁区对三档一致生效——
  安全面不做「高权限可绕过」的口子）；MCP / LSP / bash 的读行为不在本域
  （各有治理面）。

## Capabilities

### 新增能力域

- `read-zones`：通用读路径的默认禁区、项目级追加禁区与损坏即全拒语义。

## Impact

- `crates/dilu-core/src/tools/read_policy.rs`（新）：清单、glob 匹配、装载。
- `crates/dilu-core/src/tools/file.rs`：ReadFileTool 接策略（凭据判定并入）。
- `crates/dilu-core/src/tools/search.rs`：SearchFilesTool 接策略。
- `crates/dilu-core/src/events.rs`：无新增（复用 authorization_decision，
  source=read_policy；评审偏差记录见 design.md D5）。
- `crates/dilu/src/runtime.rs`：构造 ToolContext 时挂策略（含 mtime 热生效）。
- 会话文件与对外协议无新增记录 kind；旧版本读到本项目产出的审计事件按既有
  口径跳过。
