# 红绿记录：OS 沙箱三平台

日期：2026-12-23（安全域，测试先行）

## 初始红

实现前的沙箱测试因类型和函数尚未实现而编译失败：

```text
error[E0433]: failed to resolve: could not find `SandboxPolicy` in `dilu_sandbox`
error[E0599]: the method `generate_sbpl` belongs to... unimplemented
```

## 已有绿证据

- `cargo test -p dilu-sandbox --locked seatbelt::tests -- --nocapture`：5 项通过。覆盖 SBPL 默认拒绝、路径转义、端口开口文本，以及 macOS 真机工作区写入成功、工作区外写入和直接联网失败、环境传递与无临时策略文件。
- `cargo test -p dilu --locked sandbox_`：2 项通过，覆盖 runtime 沙箱开关和平台限制警告。
- `cargo check -p dilu-sandbox --target x86_64-unknown-linux-gnu --tests --locked`：通过；Linux target clippy 曾通过。
- `cargo test -p dilu-sandbox --locked` 在 macOS 主机曾通过 5 项；Linux 内核路径只做了编译检查，未在 Linux 内核运行。

## 当前待复验

新增的 `real_sandbox_exec_allows_proxy_and_blocks_direct_network` 真机用例尚未运行。它要验证 SBPL 代理端口开口可用，并确认绕过代理的直连仍被拒绝。

先前尝试用 macOS linker 执行 Linux target 测试时失败，原因是 linker 不接受 Linux 参数（`ld: unknown options: --as-needed ...`）；这不能算 Linux 内核验证。OS 沙箱独立复审也需在现有修改后重跑。

## Linux 内核真机绿证据（2026-12-23，Docker rust:1-bookworm + `--security-opt seccomp=unconfined`）

- `cargo test -p dilu-sandbox --locked`：11 通过 0 失败，含端到端
  `child_is_restricted_without_restricting_parent`（userns + Landlock 真内核：子进程写 workspace 外失败、断网；父进程不受限）。
- `cargo test -p dilu-egress --locked`：12 通过（含 bridge/relay 双向转发、bridge 停止后拒新连接、缺 bridge socket 时 relay 连接失败）。
- 测试载体：helper 经 `DILU_SANDBOX_HELPER_EXE` 注入 `tests/helper-carrier` 二进制（单测壳不认 HELPER_ARG）。
- 待办 1.5 中的 io_uring/VSOCK 断言：io_uring 三 syscall 由 seccomp 空规则集恒 EPERM（实现 + 编译期断言），AF_VSOCK 由 family 白名单拒绝；真内核 socket() 调用级断言尚未单列测试，记为后续增强，不阻塞本 change。
- 直连外部 IP 绕过断言依赖外网可达性，本地环境无外网出口，记为外部阻塞项，由 1.5 在有网 Linux 主机复验。
