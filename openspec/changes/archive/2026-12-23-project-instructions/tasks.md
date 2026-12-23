# Tasks

## 1. 发现模块（测试先行域：会话存储注入面，先红后绿）

- [x] 1.1 红：`instructions::tests` 编译失败（模块不存在）。
      （红记录：`cargo test -p dilu-core --locked instructions` 模块不存在时过滤 0 测试；
      实现前接口不存在。后续 clippy 追红：expect 禁用清单 14 错。）
- [x] 1.2 `dilu-core/src/instructions.rs`：`collect_project_instructions(workspace, compat_env)`
      纯函数 + 64 KiB 截断 + `.claude` 回退；绿记录全分支用例通过。
      （绿记录：7/7 过；截断断言首版写错（< 64KiB+1 但标记行另加长度），改为精确等长断言。）
- [x] 1.3 AgentLoop system 组装接入 + mock 集成测试；`cargo test -p dilu-core --locked`、
      clippy、fmt 全绿。
      （绿记录：workspace 176 passed / 3 ignored，clippy -D warnings，fmt；
      runtime 集成测试 `project_instructions_land_in_the_first_system_message` 过。）
- [x] 2.2 独立评审。
      （结论：通过附说明。P1 符号链接指令文件可重定向读取 → read_truncated 改
      symlink_metadata 预检 + Unix 测试；P2 空白文件空段 → trim 过滤 + 测试。
      复验：instructions 9/9，workspace 178 passed / 3 ignored，clippy/fmt 绿。）

## 2. 验证与收尾

- [x] 2.1 workspace 全量测试 + clippy + fmt + `openspec validate --all --strict`。
- [x] 2.3 归档本 change，ROADMAP M1「AGENTS.md 项目指令」勾稽回写。
