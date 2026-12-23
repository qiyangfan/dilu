# btw 旁路提问（btw-side-channel）

## Why

ADR-0017 第二批 M1 条目：用户在主任务运行中（或空闲时）需要一个**不进主对话上下文**
的插问通道——问题用当前会话上下文作为背景，独立回答，主对话的提示缓存与任务焦点
不受影响；答案由用户显式决定是否带回主对话。排队（prompt-injection-points）是
「意图进入主对话的下一条指令」，btw 是「不干扰主任务的插问」，两者语义互补。

分叉基建已由 session-fork-export 交付（fork_from / read_path / MemoryJournal 先例），
本 change 复用该基建，不新增存储机制。

## What Changes

- 新增 `ask_btw(question)` 后端动作：以**主对话活跃分支的当前消息快照**为背景上下文，
  在独立上下文跑一轮**零工具**问答（单次 provider 调用，一问一答无工具轮——
  插问是问答不是任务执行），返回答案文本。
- btw 问答落主会话文件：两条 `agent.btw` kind 记录（问 + 答，parent 接活跃 tip），
  **不产生 `agent.message` 记录**——重开/续对话/导出都不含 btw 内容（不进主对话上下文
  的存储面表达；Article 4：记录落盘、永不删，且树内可审计）。
- 「带回主对话」= 用户显式键位（btw 答案显示后按 Ctrl+G），
  把「[btw] 问题\n[btw answer] 答案」作为一条 user 消息经既有注入通道
  （pending_injections）进入主对话——走 prompt-injection-points 的工具边界注入，
  复用全部打断/去重语义；无「已带回」标记，重复带回 = 用户显式重复动作（幂等无害）。
- TUI 键位：Ctrl+B 发起 btw（输入框内容为问题，busy 时也可用——插问不干扰主任务）；
  Ctrl+G 把最近一条 btw 问答带回主对话（带回后该条标记已带回，不可重复带回）。
- busy 状态冲突处理：btw 后端动作与主回合共用一个 worker 线程，worker 忙于主回合时
  btw 命令排队在主回合之后处理（不做并发第二 worker——provider 客户端非并发安全面）。

## Non-goals

- 不做 btw 并发执行（主回合运行中同步插问）——单 worker 排队已满足 M1；
  并发化需 provider 客户端并发安全审计，另立 change。
- 不做 btw 多轮对话（一问一答；追问 = 再按 Ctrl+B 新开一条）。
- 不做 btw 分支切换（btw 不是活跃分支，只是落盘的旁路记录；「回溯到 btw」无意义）。
- 不做模型主动发起 btw（模型无该工具；插问权在用户，ADR-0017 硬语义 ③ 同口径）。
- 不做 btw 答案自动带回（带回必须用户显式动作；自动带回 = 污染主对话，ADR-0017
  被否决备选同理由）。
- 不做 btw 历史浏览 UI（落盘记录可经导出/文件查看；TUI 列表 M3 候选）。

## Capability Impact

- 新增能力域：`btw-side-channel`（spec delta 见 specs/btw-side-channel/spec.md）。
- 既有能力域零改动：session-fork（fork 语义不动）、prompt-injection（注入通道原样复用）、
  agent-session（新增一种 kind，不改既有 kind 语义；reopen 对未知 kind 已是跳过语义）。
