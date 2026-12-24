# Tasks

## 1. 回归测试先行（红）

- [x] 1.1 并发批准共享代不丢条目：多线程同时 `note_approval` 不同动作，断言共享代 entries 含全部条目（现状红：整体替换互相覆盖）
- [x] 1.2 持久化原子性：伪造 persist 中途失败（临时文件残留 / 目标为目录），断言旧 `approvals.json` 字节不变、装载仍成功

## 2. 实现（绿）

- [x] 2.1 `persist_cache` 改同目录 create_new 临时文件 + sync + rename 原子替换，失败清理（approval.rs，按 design D1/D4）
- [x] 2.2 `note_approval` 共享代路径改锁内 push 单条（approval.rs:443-455，按 design D2）

## 3. 验证与收口

- [x] 3.1 dilu-core 定向测试 + 全工作区 `cargo test`、`cargo clippy --all-targets -D warnings` 全绿
- [x] 3.2 `openspec validate --all --strict` 通过，主规格同步，ROADMAP 勾稽（ADR-0024 已写，索引已更）
