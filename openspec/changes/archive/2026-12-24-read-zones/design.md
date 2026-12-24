# 设计：读权限差异化——读禁区策略

## D1 策略形态：纯路径形态，不嗅探

与 secret-path-hygiene 同一口径：只看路径形态，不读内容判断。理由：内容嗅探
有误报/漏报且要读进内存才能判，安全面不变量必须「判完才读」。glob 只需两档
通配（`**` 跨段、`*` 段内），自写 ~40 行匹配器，不引新依赖（deny.toml 白名单
纪律；glob crate 对单点需求是超配）。

## D2 默认清单 = 凭据清单 ∪ `.dilu/**`

`.dilu/` 是机制保留区：memory（有专用工具与行数守护）、trust.json（信任基线）、
audit-*.jsonl（防篡改账面）、trash（回收站 payload）、rollback（回滚快照）。
通用读路径直接读它们 = 绕过各自守护语义。记忆照走 memory_read（其 spec 保证
只读档可用），不被本策略影响。

被否决备选：只加 `.dilu/memory`（最小面）——留下 trust/audit/trash 可被通用
读路径读走的口子，正好复刻行业「读基本不管」的失守点，故整段保留区默认拒。

## D3 项目级扩展只增不减

`read-policy.json.additional_denied` 与默认清单取并集；无「移除默认项」配置。
理由：宪法 Article 2（分析不了的拒绝）、Article 3（默认减法只增不减）；移除
口子等于把安全决定权交给被治理的会话自身（config 就在被读的 workspace 里）。

## D4 损坏即全拒（fail closed）

`read-policy.json` 解析失败 / pattern 非法 / 读文件 IO 错（非不存在）→ 本会话
所有通用读与搜索整体拒绝，错误文本确定（指明文件与原因），与 approval-cache
「损坏 = 拒动作」同型。不降级为「忽略坏文件照常读」——那会 teaching 用户留一个
永久绕过口。恢复 = 修正或删除该文件（mtime 变更即时生效）。

## D5 执行点与审计

- `read_file`：策略拒 = 确定性错误 `path is denied by read policy` + 审计事件
  `read_policy_denial`（字段与 credential_denial 同型：action/target 摘要/policy）。
- `search_files`：逐文件跳过（与凭据条目同口径，不回显名字——名字本身也是
  信息），结果如实标注 skipped 数。
- 审计事件进既有 event bus（audit-event-stream 永远在线口径不变）。
- **实现偏差（独立评审 P1-1 补记）**：不新增 EventKind，复用既有
  `authorization_decision`（decision=denied，source=read_policy）承载上述
  语义——与 credential_policy 同型字段，audit/trace/hooks 订阅面零改动。
  spec 文本「read_policy_denial 事件」指这一决策记录本身，不要求新 kind。
- **edit 同口径拦截（独立评审 P2-2 补记）**：spec 字面只写 read_file /
  search_files；edit 的读半段同走禁区拦截是超出字面的合理加固——edit 先读
  后改，读半段放行等于保留区可被改写，与 D2 初衷相悶，故一并拦截。
- **已知边界（独立评审 P2-1 补记）**：workspace 内符号链接指向保留区文件
  可读穿（模型侧无建 symlink 的工具、edit 写路径已拒 symlink，需外部写入
  手段）；未来开放建 symlink 能力时须升级处理（如 open 后核验 nofollow）。
- **路径归一化（独立评审 P0-1 修复）**：判定前对 components 归一（滤 CurDir、
  ParentDir 弹段），`./.dilu/x`、`a/../.dilu/x` 伪装形态同拒；非 UTF-8 段
  不匹配字面 pattern、`*` 段仍通配（少匹配 = 少拒，安全方向）。

## D6 装载与热生效

`ReadPolicy::load(dir)`：装载 `.dilu/read-policy.json` 并记录 mtime。
**实现偏差（独立评审确认）**：挂 ToolContext 私有字段 `read_policy: ReadPolicy`
（非 Option，构造期无条件装载，design 原案 `Option<Arc<ReadPolicy>>` + mtime
缓存被否——None = 旧行为违背 fail closed）；ToolContext 每回合新建，热生效
天然成立，无需运行期缓存。装载失败（磁盘错）= 全拒语义（D4），不 panic。

## D7 测试先行（安全域，先红后绿）

红：`.dilu/memory/MEMORY.md` 经 read_file 可读（现状）；
`additional_denied: ["secrets/**"]` 无效；search 命中禁区文件。
绿：默认拒 `.dilu/**`；追加清单生效；损坏文件全拒；mtime 热生效；
memory_read 通道不受影响；搜索 skipped 计数如实。
