# 任务：OS 沙箱三平台

## 1. 测试先行

- [x] 1.1 验证默认策略为工作区可写、网络关闭；SBPL 断言含默认拒绝与工作区规则。
- [x] 1.2 Linux 主机上验证 user namespace、Landlock 或只读 mount 不可用时拒绝启动（helper 任意一步失败即 exit 非零且目标不执行）。2026-12-26 Ubuntu 26.04 裸机（AppArmor 默认禁非特权 userns）验证：`userns_blocked_fails_closed_target_never_runs` 真断言分支全绿——launch 返回 Setup 错误（含 "helper"）、目标 marker 未落盘。
- [x] 1.3 macOS 真机验证默认拒网和代理开口；真实用例证明经代理可达、绕过代理直连失败。
- [x] 1.4 Linux 真机先写红测试：workspace 可写、`.git` 与 worktree Git 元数据只读、namespace 失败时目标命令未运行。2026-12-26 Ubuntu 裸机全绿：`setup_injections_fail_closed_target_never_runs`（workspace 非目录、`.git` 符号链接诱骗）、`git_metadata_readonly_workspace_writable`、`child_is_restricted_without_restricting_parent`。
- [x] 1.5 Linux 真机先写红测试：放行域名经 UDS relay 成功，同端口直连外部 IP 失败，io_uring 与 VSOCK 入口不可用。2026-12-26 有外网 Ubuntu 裸机全绿：`egress_relay_tunnels_allowlist_and_blocks_bypass` 一测覆盖四断言 + relay 随目标退出清理；期间修复两个真机暴露缺陷（见 red-record.md 2026-12-26 节）。

## 2. 实现

- [x] 2.1 `SandboxPolicy`、`SandboxLaunchError`、`SandboxLauncher` 与平台启动入口。
- [x] 2.2 Landlock + seccomp 旧版基础已实现；端口限制不能挡同端口外部 IP，也不能收回 `.git` 的父目录写授权，由 ADR-0020 方案取代这两项职责。
- [x] 2.3 macOS 通过 `sandbox-exec -p` 传入 SBPL，不写临时策略文件。
- [x] 2.4 Windows 不提供 OS 级沙箱；启用时 runtime 输出降级警告。
- [x] 2.5 `ToolContext`、AgentLoop 与同步/后台子代理继承同一沙箱启动器。
- [x] 2.6 Linux-only 依赖许可与锁文件已核对。
- [x] 2.7 macOS 代理开口真机用例已通过。
- [x] 2.8 同一 Dilu 可执行文件的 Linux helper：UID/GID 映射、mount namespace、private propagation 与有界 IPC；准备失败时返回错误。
- [x] 2.9 `.git` 递归只读挂载；验证 worktree 指针，拒绝符号链接或无法验证的目标。
- [x] 2.10 网络关闭时创建空 network namespace；配置 egress 时拉起 loopback relay，并限制 Landlock TCP 端口。
- [x] 2.11 seccomp 拒绝非 TCP socket、VSOCK 和 io_uring；关闭继承 fd、收回 capabilities，目标由 helper exec。
- [x] 2.12 Linux helper 与 bridge 生命周期联动；目标结束或被终止后 relay 退出。

## 3. 验证与收尾

- [x] 3.1 `cargo test -p dilu-egress -p dilu-sandbox -p dilu --locked`（105 绿 0 红，2026-12-23 macOS）+ Linux target `cargo check --tests`（x86_64-unknown-linux-gnu 通过）+ clippy -D warnings 与 fmt 复验通过。
- [x] 3.2 Linux 主机集成测试覆盖 `.git`、namespace fail closed、代理放行与直连绕过、relay 清理。2026-12-26 Ubuntu 26.04.1 LTS 裸机（kernel 7.0.0-48-generic，外网可达）：`cargo test -p dilu-sandbox --locked` 15 绿 0 红（userns 放开时全链路真跑）；全仓 490 绿 0 红；clippy -D warnings 干净。
- [x] 3.3 独立评审当前完整实现（只读 scout，覆盖默认拒绝、子代理继承、路径与网络边界、降级提示）：无 P0/P1，6 条 P2；注释级两条已修，spec 字面偏差已补显式豁免条目，其余 3 条为本地同 UID 威胁模型外的记录级结论。
- [x] 3.4 修复评审问题、严格校验 OpenSpec（已过 strict）；Linux 内核运行验证已完成（tasks 1.2/1.4/1.5/3.2 全绿，2026-12-26 Ubuntu 裸机）；2026-12-26 归档 + ROADMAP 回写。

旧阶段红绿记录保留在 `red-record.md`。交叉编译不计作 Linux 内核运行通过。
