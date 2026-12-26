# Proposal

## Why

RULER、LongMemEval、ContextBench 以及无损/有损压缩对照都需要能由脚本启动、读取结果并在完成后退出的 harness。当前 Dilu 的普通启动路径最终进入 TUI；评测程序没有受支持的非交互入口。`RuntimeBackend` 已能复用现有 provider、工具、会话和权限，因此缺口在命令行接线，不需要另造 agent runtime。

竞品调研显示，多款主流 harness 提供面向脚本的一次运行命令，并在最终文本之外提供 JSON 或事件流输出。无人值守时的审批策略因产品而异：MiniMax 和 Step 明确拒绝或终止需要人确认的操作，Kimi print mode 则默认 auto 权限。Dilu 沿用自己的权限与拒绝审计契约，不照搬其他产品的自动授权默认。ZCode 官方命令文档目前只证明了 TUI 斜杠命令，尚不能确认它有等价的单次无交互运行入口。

## What Changes

- 新增 `dilu run [OPTIONS] [PROMPT]` 单次运行命令；没有位置参数时从管道标准输入读取提示词，不启动 TUI。
- 默认输出最终文本；支持版本化 JSONL 事件流，诊断信息写入标准错误。
- 支持 `--session-file PATH` 选择或续用现有 Dilu 会话文件，未指定时沿用现有会话路径规则。
- 非交互运行复用现有权限判定、沙箱、信任检查、hooks、provider 和会话写入；需要人类审批且没有已有授权依据时立即拒绝并记审计，不自动批准、不等待 TUI 超时。
- 不改变无参数启动的交互行为，也不改变现有 `version`、`update`、`tool-docs` 命令。

### Non-goals

- 不实现 HTTP 服务、SDK、MCP server、RPC 模式或常驻后台进程；本 change 只提供同一可执行文件的一次性命令行入口。
- 不新增模型 provider、权限档位、审批绕过开关、沙箱策略或面向评测集的专用逻辑。
- 不实现 RULER、LongMemEval、ContextBench 数据集下载、评分器或 benchmark runner；这些以本接口为基础另行立项。
- 不支持多个进程共用一个会话文件；并行评测 worker 必须各用独立路径。
- 不调整 TUI 的交互、排队、审批或会话行为。

## Capabilities

### New Capabilities

- `headless-runner`: 通过 `dilu run` 在无交互终端中执行单次提示词，提供文本或版本化 JSONL 输出，保留现有运行时安全与会话契约。

### Modified Capabilities

- 无。现有权限规格已要求无审批网关时拒绝并记审计；本 change 让 headless 运行路径遵守该契约。

## Impact

- 主要改动落在 `crates/dilu/src/main.rs` 与 `crates/dilu/src/runtime.rs`，并新增 CLI、权限、会话和事件输出测试。
- `crates/dilu-core/src/events.rs` 的现有安全摘要事件作为 JSONL 进度事件来源；不把工具输入、工具输出或凭据复制到进度事件。
- 使用 Rust 标准库处理参数与标准输入，不新增 CLI 解析依赖；不增加 workspace crate。
- 文档更新 `README.md`，给出命令用法、输出格式和会话文件示例。
- 遵循 ADR-0001 单一可执行文件、ADR-0005 沙箱边界、ADR-0015 同一审批引擎与权限只减不增、ADR-0017 内核控制面、ADR-0018 统一事件总线与预算约束；沿用 `agent-runtime`、`application-permissions`、`session-storage` 的现有契约。

## 竞品调研记录

| Harness | 官方无交互入口 | 对本 change 的参考 |
|---|---|---|
| Codex | `codex exec`；文本输出或 `--json` JSONL；支持 stdin、输出 schema 和会话续跑 | 子命令、stdout/stderr 分工、事件模式 |
| Pi | `-p/--print`、JSONL event mode、RPC mode；非 TTY 可走 print | 清楚区分一次运行、事件流和进程集成；Dilu 只取一次运行与事件流 |
| OpenCode | `opencode run` 可供脚本调用 | 明确使用 `run` 子命令，保留默认 TUI |
| Claude Code | `claude -p`，支持结构化输出和会话续接 | 无交互单次 prompt 与结构化结果 |
| Kimi Code | `kimi -p`，text 或 `stream-json`，有 session flags | 机器事件和会话选项；其 print mode 默认 auto 权限，Dilu 不照搬自动授权 |
| DeepSeek Harness | `dsh --profile headless`；`--json` 事件、session ID、stdin | headless 配置与交互配置分开；沿用同一安全默认 |
| MiniMax Code | `mcode exec`；text、JSON、NDJSON；headless 拒绝 `--permission ask` | 机器输出及明确拒绝无人处理的审批 |
| MiMo Code | `mimo run`；JSON event format；session/continue/fork | `run` 子命令、事件与会话接口；危险权限绕过保持显式 |
| Step Code | `step -p`；stdin、no-session 和非交互审批拒绝策略 | 明确定义无人确认时的失败行为 |
| ZCode | 当前官方 commands 页面列的是 TUI 斜杠命令 | 尚无可核实的 headless 等价入口，不据此推断产品没有该能力 |

官方资料：

- Codex: https://developers.openai.com/codex/non-interactive-mode
- Pi: https://github.com/badlogic/pi-mono/blob/main/packages/coding-agent/README.md
- OpenCode: https://opencode.ai/docs/cli/
- Claude Code: https://code.claude.com/docs/en/headless
- Kimi Code: https://www.kimi.com/code/docs/en/kimi-code-cli/reference/kimi-command.html
- DeepSeek Harness: https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/bundle/headless/README.md
- MiniMax Code: https://code.minimax.io/docs/cli/automation
- MiMo Code: https://mimo.xiaomi.com/mimocode/cli-options
- Step Code CLI: https://platform.stepfun.ai/docs/en/step-code/reference/cli
- Step Code permissions: https://platform.stepfun.ai/docs/en/step-code/guides/permissions
- ZCode commands: https://zcode.z.ai/en/docs/commands
