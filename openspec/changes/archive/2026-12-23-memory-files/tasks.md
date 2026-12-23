# memory-files Tasks

## 1. dilu-core 记忆模块（测试先行域：会话注入 + 权限，先红后绿）

- [x] 1.1 红：`memory` 模块不存在，`MemoryReadTool` 等引用编译失败。
      （实际红法：模块壳先行、`execute` 全部返回 Io、占位测试 `todo!` 必失败——
      `cargo test -p dilu-core --locked memory::` 1 failed / 99 filtered；
      记录见 red-record.md。）
- [x] 1.2 `memory.rs`：目录布局 + 路径白名单 + 行数守护 + `.bak` 回退
      纯函数与工具实现；单测绿（超行数拒、副本落盘、白名单拒 `..`/绝对路径）。
      （10 个 memory 测试全绿；crate 全量 109 unit + 3 integration；
      clippy -D warnings、fmt 绿。绿记录：`cargo test -p dilu-core --locked`。）
- [x] 1.3 权限矩阵：三工具 read/write 映射用例；只读档拒写绿记录。
      （application_permissions 新增 memory_tools_follow_the_read_write_matrix：
      三档矩阵 + 只读档端到端拒写；`--test application_permissions` 4 passed。）
- [x] 1.4 `load_index` 注入：system 拼装位用例（有索引注入、无目录跳过、
      会话中写不回灌——后两条跑 runtime 集成测试）。
      （AgentLoop 新增 with_memory_index，system 拼装序 = 提示词→项目指令→
      技能索引→记忆索引，空文本跳过 = 无目录跳过；runtime 两条集成测试绿。）

## 2. dilu 接线与收尾

- [x] 2.1 `build_registry` 注册三工具；`RuntimeBackend::build` 注入接线；
      集成测试绿。
      （config 工具列表断言含三记忆工具；runtime build() 经
      memory::index_section 读入、respond() 传 AgentLoop；
      绿记录：`cargo test -p dilu --locked` 43 passed，clippy/fmt 绿。）
- [x] 2.2 workspace 全量测试 + clippy + fmt + `openspec validate --all --strict`。
      （绿记录：workspace 全量 210 passed / 3 ignored（dilu 43、dilu-core 109+4+12+7+3
      等，全 0 failed）；`cargo clippy --workspace --all-targets --locked -- -D warnings`
      绿；`cargo fmt --all -- --check` 绿；`openspec validate memory-files --strict`
      valid。）
- [x] 2.3 独立评审（注入 append-only 语义 + 权限映射 + 守护绕过面）。
      （评审结论 OK with notes：注入不回灌、权限无提权面、路径白名单无实证绕过、
      台账相符。P1 通用 write_file/edit_file 直写 .dilu/memory 绕守护——已修：
      file.rs 新增 reject_reserved_memory_path 拦截写/编辑，附测试
      generic_write_and_edit_reject_reserved_memory_paths（保留路径拒 + 非保留路径
      不受影响）；dilu-core 110 unit 全绿，clippy/fmt 绿。P2 write_direct 非原子——已修：
      memory.rs 复用 file::atomic_write（temp+rename+fsync+symlink 拒绝，
      file.rs:265 改 pub(crate)）。P3 已处理：.bak 名检查挪到函数开头、
      读路径只打开不建目录（附回归测试 read_on_missing_memory_dir_returns_
      io_without_creating）、行数守护挪到授权之后、真 IO 错误与无记忆同归
      None 的静默降级维持现状（runtime.rs:193 注释已声明，日志系统属 trace
      订阅者条目范围）。剩余两条不改代码：不回灌测试形态弱于 spec 字面
      （机制由空 journal 门兑底，属加固项）、proposal 用户级措辞与交付差
      （用户级记忆本 change 不接线，归档时在 design.md 记一句信任假设）。）
- [x] 2.3b design.md 补记信任假设：MEMORY.md 内容逐字注入首条 system，
      与项目指令同信任级（持久化提示注入面，评审 P3）。
- [x] 2.4 归档本 change，ROADMAP M1 记忆条目勾稽回写。
