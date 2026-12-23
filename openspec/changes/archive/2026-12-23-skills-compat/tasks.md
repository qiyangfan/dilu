# Tasks

## 1. dilu-core 技能扫描

- [x] 1.1 红：`skills::tests` 不存在，`cargo test -p dilu-core --locked skills` 过滤 0 测试。
- [x] 1.2 `skills.rs`：`SkillEntry { name, description, path }` + `collect_skill_index(workspace)`
      纯函数；绿记录全分支用例过。
- [x] 1.3 AgentLoop system 组装追加技能索引段 + 集成测试；`cargo test -p dilu-core --locked`、
      clippy、fmt 全绿。

## 2. runtime 接线与收尾

- [x] 2.1 runtime build() 快照技能索引（与项目指令同一降级语义）；集成测试
      `skill_index_lands_in_the_first_system_message` 过。
- [x] 2.2 workspace 全量测试 + clippy + fmt + `openspec validate --all --strict`。
- [x] 2.3 独立评审（只读红线、降级语义、spec 场景逐条核对）。
      （结论 OK with notes：P1 任务状态虚标 → 已改回 [ ]，随归档流程解决；P2 文档口径
      32 KiB 虚指 → 改为「正文按需自取，索引行描述截断 160 字符」；P2 无闭合围栏宽松
      接受 → parse_frontmatter 改为耗尽未遇闭合返回 None + 测试；P2 IO Err 场景无测试
      → 接受现状，spec 注明由 runtime .ok() 兜底。）
- [ ] 2.4 归档本 change，ROADMAP M1「技能开放标准兼容」勾稽回写。
