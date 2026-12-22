# AGENTS.md — 的卢（dilu）

> AI/协作者工作契约：怎么干活看本文；红线看 [CONSTITUTION.md](CONSTITUTION.md)；
> 方向与判尺看 [docs/NORTH-STAR.md](docs/NORTH-STAR.md)。冲突时：宪法 > ADR > 本文。

## 项目一句话

**模型中立、安全优先、配置驱动**的开源 AI coding agent harness，核心 Rust，
发布形态是单一原生可执行文件。状态：立项完成，M0 未开始。
立项与调研文档在 [docs/](docs/)。

## 阅读顺序

1. [CONSTITUTION.md](CONSTITUTION.md) — 宪法红线（必读）
2. [docs/NORTH-STAR.md](docs/NORTH-STAR.md) — 定位与验收判尺
3. [docs/ROADMAP.md](docs/ROADMAP.md) — 里程碑与闸门
4. [docs/adr/README.md](docs/adr/README.md) — 决策记录索引
5. [GATES.md](GATES.md) — 门禁总表（命令 + 负向验收台账）
6. [openspec/AGENTS.md](openspec/AGENTS.md) — 规格驱动流程

## 治理分层

| 层 | 载体 | 效力 |
|---|---|---|
| 红线（不可协商） | [CONSTITUTION.md](CONSTITUTION.md) | 最高；冲突时压倒一切 |
| 决策（为什么） | [docs/adr/](docs/adr/README.md) | 只增不删；推翻须新 ADR 并在旧文标注 |
| 行为契约（是什么） | openspec/specs/ | 归档后是行为唯一权威口径 |
| 提案（怎么改） | openspec/changes/ | propose → apply → 评审 → archive |
| 完成定义（何时算完） | [GATES.md](GATES.md) + Makefile | `make check` 全绿 |

## 常用命令

```bash
make check   # 全量门禁 = 完成的唯一标准（fmt/lint/test/deny/secrets/doclink/spec-check/ci-lint）
make hooks   # 安装 pre-commit 钩子（首次克隆后执行）
cargo test --workspace --locked                                # 只跑测试
cargo clippy --workspace --all-targets --locked -- -D warnings # 只跑 lint
cargo generate-lockfile                                        # 改依赖后重新锁版
```

## 铁律摘要（全文见宪法）

1. 三立场（中立/安全/配置驱动）是身份：削弱任一的改动不得合入（Article 1）
2. 安全面 fail closed；分析不了的命令拒绝，不猜（Article 2）
3. 密钥永不托管；KEY/SECRET/TOKEN 环境变量默认不透传（Article 3）
4. 会话原始记录永不删；旧格式永远能读；对外接口带版本化迁移链（Article 4）
5. 自主任务带预算熔断；子代理权限只减不增（Article 6）
6. 诚实：没做就写没做；存疑不写成结论；数字注口径（Article 8）
7. `make check` 全绿才算完成；测试先行域（安全/权限/协议/会话/压缩）先红后绿（Article 9）
8. git 写操作（commit / push / 合并）必须用户逐次明确指令，不得自行执行
9. 文档/注释/提交信息中文；日志与 CLI 用户可见文本英文
10. 决策进 ADR（写被否决备选与翻转条件）；行为契约进 openspec specs

## 前置阅读（按改动区域）

| 改什么 | 先读 |
|---|---|
| 模型接入 / 协议层 | ADR-0004 + ADR-0006 + 技术附录-压缩 §二（服务端压缩接口） |
| 安全 / 沙箱 / 权限 | ADR-0005 + ADR-0006 + docs/技术附录-安全与协议.md |
| 上下文 / 压缩 / 缓存 | ADR-0007 + docs/技术附录-超长上下文与动态压缩全景.md |
| 会话存储 / 迁移 | 宪法 Article 4 + 立项报告 §四A |
| 编辑 / 导航 / LSP | ADR-0014（三层栈）+ ADR-0013（锚点细案）+ 立项报告 §四D |
| 搜索 / 工具发现 | ADR-0019 + ADR-0015（tool_search）|
| 工具系统 / code mode / 插件 / hooks | ADR-0015 + ADR-0016 + 立项报告 §四B/§四G/§四H |
| 会话交互（排队/插入/打断/btw/回溯） | ADR-0017 + 立项报告 §四J/§四D |
| 后台任务（bash/子代理后台） | ADR-0018 + 立项报告 §四B/§四E |
| 记忆系统 | ADR-0008 |
| 新增依赖 | deny.toml 白名单 + GATES.md 供应链条目；许可不在白名单先议 |
| 任何改动 | openspec/AGENTS.md（规格驱动流程） |

## 参考项目纪律

| 项目 | 可参考 | 不可照抄 |
|---|---|---|
| codex-rs（Apache-2.0） | 沙箱实现、审批策略 | OpenAI 生态绑定部分 |
| anthropics/sandbox-runtime（Apache-2.0） | 沙箱底座（可搬，ADR-0005） | — |
| opencode / pi（TS 系） | 功能设计、协议行为 | 代码（TS）、fork 式搬运（教训 2） |
| 其余竞品 | docs/附录-竞品调研-11项目.md 的结论 | 商标与文档文本 |

Apache-2.0 代码搬入须在文件头保留原许可声明与归属；无许可代码只学设计、不搬实现。

## 代码规范

- 标识符英文，注释中文；注释只写代码看不出的东西（写为什么，不写是什么）
- `unwrap` / `expect` 禁用（根 Cargo.toml deny；测试代码 crate 内 `cfg_attr(test, allow)` 放行）
- 错误处理用显式类型，panic 路径必须显式设计
- unsafe：逐块 SAFETY 注释、集中封装在沙箱模块、新增 unsafe 面先 ADR（Article 9）
- clippy `-D warnings` 是底线；函数过长、嵌套过深先拆再提交

## HANDOFF 纪律

- 位置：docs/HANDOFF.md，gitignore 仅本地（开源仓，交接含本地语境不入库，家族纪律）
- 上限 30 行，四块：当前状态 / 下一步 / 开放决策项 / 验收记录
- 每次交接整体重写，禁追加；验收记录贴命令与输出摘要

## 提交纪律

- 格式：`<type>(<scope>): 中文主题`，type ∈ feat/fix/docs/refactor/test/chore/ci
- 一个提交一件事；`make check` 全绿才提交
- 提交属 git 写操作：须用户逐次明确指令（铁律 8）
