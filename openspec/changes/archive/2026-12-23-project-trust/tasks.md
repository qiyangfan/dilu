# 任务：项目信任闸

## 1. 核心实现

- [x] 1.1 先写信任记录测试并观察未实现时编译失败；红证据见 `red-record.md`。
- [x] 1.2 建立版本化 `TrustRecord`；比较工作区路径、项目指令与技能摘要；损坏、版本未知、符号链接和摘要变化均拒绝；新记录使用私有目录/文件权限且不覆盖既有路径。
- [x] 1.3 对最新修改重跑 core clippy 与 fmt（2026-12-23：`cargo clippy -p dilu-core --all-targets --locked -- -D warnings` 0 error，`cargo fmt --check` 通过）。

## 2. Runtime 接线

- [x] 2.1 先写篡改指令和兼容模式测试；原先 runtime 未接线时测试失败，见 `red-record.md`。
- [x] 2.2 在读取项目指令和技能前校验信任；trust 与后续指令收集使用同一个 `compat_env`。
- [x] 2.3 检索 runtime/config，确认没有环境变量或配置项能静默跳过信任校验（2026-12-23：runtime.rs:223 是唯一生产调用点，传入的 `compat_env` 与随后收集指令一致；config.rs 无 trust 相关开关；trust.rs 自身不读环境变量，仅测试调用 `verify_trust`）。

## 3. 验证与收尾

- [x] 3.1 对信任文件读写、符号链接与信任时机做独立安全评审（2026-12-23 只读 scout）：2 条 P1 均已修复——P1-1 技能面 symlink 跟随（skills.rs 新增 is_symlink 防线 + 4 场景回归测试，绿）；P1-2 trust.json 可随 PR 入库（.gitignore 加 `.dilu/` + load_record 拒载 git 跟踪记录 + 回归测试，绿）；P2-1 二读 TOCTOU、P2-2 trust.json 换入窗口为记录级结论（需本地并发写者）。
- [x] 3.2 `openspec validate project-trust --strict`（2026-12-23：Change 'project-trust' is valid；os-sandbox 与 egress-proxy 同批复验均 valid）。
- [x] 3.3 复跑 12→14 项 trust 单测（14 绿，含新增 2 项评审回归）和 runtime 兼容模式测试（3 绿）；M2 阶段门禁在 M2 收尾统一跑（任务 #5）。全量门禁未通过前不归档或回写 M2 完成状态。
