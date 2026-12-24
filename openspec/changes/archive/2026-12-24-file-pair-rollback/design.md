# file-pair-rollback 设计

## D1 触达收集在 dilu-core，快照与回滚在 dilu（分层）

`AgentLoop` 只负责「成功执行了哪些变更动作、动作前文件长什么样」——这是工具执行
路径上的事实，dilu-core 天然可见。快照落盘、git 锚点、确认问答、回滚执行全是
宿主职责，放 dilu 运行时（workspace PathBuf、审批通道、SessionJournal 都在那）。

接口：`FileTouch { action: String, path: String, prior: Option<Vec<u8>>,
oversize: bool, recycle_entry: Option<String> }`，经
`Arc<Mutex<Vec<FileTouch>>>` 回合缝传递（`with_file_touches`，None = 语义与
现状完全一致，子代理也照常可用）。execute_tool 在工具执行成功后追加：

- WriteFile / EditFile：执行**前**读目标文件原字节（不存在 = prior 为空、
  动作语义为「新建」）；>1 MiB 只置 `oversize: true`，不携带内容。
- DeleteFile：工具返回 `entry_id` → 记 `recycle_entry`（原内容已在回收站）。
- RestoreFile：记恢复到的路径（回滚 = 再删一次进回收站）。
- 失败 / 被拒 / hook 否决的调用不记（工作区没变）。

被否决备选：经 event_bus 发触达事件让运行时订阅——事件语义是观测不是数据传递，
快照字节走总线会进日志订阅者视野（内容泄漏面），否决。

## D2 锚点记录与快照布局（append-only）

回合结束（respond 成功返回）触达非空时：

1. 快照写 `<workspace>/.dilu/rollback/<user 记录 ID>/<原相对路径>`
   （prior 字节；新建动作无快照文件）。写失败 = 该项标不可恢复，不阻断回合。
2. 会话追加 `agent.file_anchor` 记录：
   `{"user": <user 记录 ID>, "git": <sha|null>, "touches": [{action, path,
   oversize, recycle_entry, snap: <bool>}]}`。

git 锚点：回合开始时工作区 `.git` 存在则 `git rev-parse HEAD`（失败 = null，
不阻断）；非仓库恒 null。锚点只存 sha，不在回合开始做任何 git 写操作。

user 记录 ID 取回合结束后 `last_user_record_id()`——回合内有排队注入时这是
最后一条注入消息的 ID，锚点仍落在「本回合触达之后最近的分支点」，回溯到该点
之前的语义不受影响（记录在 design 层面如实声明，不装精确）。

被否决备选：快照进会话文件（会话记录 = 历史，塞文件字节让 JSONL 膨胀且读路径
变重，磁盘布局放 `.dilu/rollback/` 更平）；否决。

## D3 回滚执行：确认优先，逐路径最小动作

回溯 / 撤回 / 编辑成功后：收集活跃分支被裁掉部分里的 `agent.file_anchor`
记录（`activate_branch` 后的视图差：回退点之后的锚点 = 被回退回合）。

- 无锚点 → 直接返回现状文案（与 conversation-rewind 行为一致）。
- 有锚点 → 审批通道发确认文案（逐文件清单 + 动作）：
  - 批准：新→删除进回收站（DeleteFileTool 同守卫链语义，直接内部执行 rename）；
    改→快照字节临时文件 + 同目录改名写回；删→按 `recycle_entry` 从回收站恢复
    （目标被占 = 如实报项）。覆写但快照缺（`existed` = true）= 不可恢复：跳过
    并如实上报，不把当前内容当「新建」扔回收站。git 锚点只记录回合起点 sha
    供回溯定位，不执行 `git checkout` 之类的恢复写操作（提交树恢复会连带冲掉
    触达路径之外未提交改动，被否决）。逐文件独立，单文件失败不回滚已完成的
    文件（各自留提示），绝不反向重试。
  - 拒绝 / 无通道 / 超时：文件保持现状，文案明说「文件未回滚」。
- 回滚结局（无论成败）追加 `agent.file_rollback` 记录
  `{"for": [<anchor 记录 ID>], "files": [{path, outcome}]}`——append-only。

超限（oversize）路径永远跳过并上屏；`.dilu/` 内路径不入触达（工具守卫已拒）。

## D4 确认通道复用审批问答（TUI 零改动）

`ApprovalGate::prompt` 已有完整 y/n 问答桥（worker 阻塞等答案、TUI 循环空闲时
也轮询 `drain_approval_requests`）。回溯发生在空闲期，复用同一通道发确认文案；
无通道（headless / 测试默认）= 视为拒绝（fail closed：没有确认能力就不动文件）。
测试用 mock gateway 注入批准 / 拒绝两路。

被否决备选：TUI 新增独立确认状态机——同一问答面再造一套渲染与键位，纯重复；否决。

## D5 会话重开与旧会话兼容

`agent.file_anchor` / `agent.file_rollback` 是未知 kind 到旧读路径的既有口径：
跳过不解析（session-storage 版本化迁移链不变）。重开后 `load()` 重放消息记录
不触达这两种 kind；回溯收集只在内存活跃视图差里做，不重读全文件。锚点记录的
`user` 记录 ID 可能在重开后活跃分支之外（用户先手动 fork 回旧分支再回溯）——
收集条件按「当前分支点之前、且回溯边界之后」的记录 ID 匹配，匹配不到的锚点
（跨分支历史）不参与本次回滚，文案如实说明。

## D6 翻转条件

- 回合内多次写同一文件导致中间状态丢失被证实为高频需求 → 快照改为逐次覆盖写
  （每次触达即时落盘，成本换中间态）。
- git 锚点恢复被证实必要（快照写失败率高到不可接受，且用户明确接受提交树恢复
  冲掉未提交改动的风险）→ 恢复 D3 原案：git 仓库优先 `git checkout <sha> --
  路径`，快照兜底。
- 审批通道在回溯场景被证实不可用率过高（headless 为主）→ 增加 CLI 显式
  `--rollback-confirm` 预授权旗标（仍走确认，只是批一次管一段）。
