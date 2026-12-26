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

## Ubuntu 裸机全链路绿证据（2026-12-26，Ubuntu 26.04.1 LTS + kernel 7.0.0-48-generic，外网可达）

- `cargo test -p dilu-sandbox --locked`：15 通过 0 失败（临时放开 sysctl 后全链路真跑，1.7s）；全仓 `cargo test --workspace --locked` 490 通过 0 失败；clippy -D warnings 干净。
- 追加确定性回归测试（外部持写 fd 制造 ETXTBSY，重试被删即红）：dilu-core `run_hook_process_recovers_from_etxtbsy`（unix 门控，真跑绿）、dilu-sandbox `etxtbsy_retry_recovers_before_target_exec`（userns 放开时真跑绿 0.10s 含 50ms 重试，实测于 20ms 释放版；评审迭代中改为 40ms 以拓宽重试被行使的窗口——重试恒在释放之后，通过/失败语义不变）；套件计数 15→16。
- `cargo test -p dilu-egress --locked`：12 通过（宿主侧链路独立验证）。
- 环境注意：Ubuntu 24.04+ 默认 `kernel.apparmor_restrict_unprivileged_userns=1`，`unshare(CLONE_NEWUSER)` 返回 EPERM，正常路径用例会走 skip 分支（假绿风险：launch 失败 → `userns_ready()`=false → skip 也打印 ok）。复验时临时置 0 跑全链路，完毕恢复 1；恢复后 `userns_blocked_fails_closed_target_never_runs` 走真断言分支全绿。识别真假绿：看套件总耗时（真跑有 unshare/mount/网络开销）或 strace。
- 真机暴露并修复的缺陷 ①：launcher `pre_exec` 的 `dup2` 会清掉新 fd 的 `O_CLOEXEC`，exec 信号 fd（101）泄漏进目标进程，launcher 等不到 EOF，运行时长 >`EXEC_GRACE`（300ms）的目标被误杀（短命令如 touch/read 不会暴露）。修复：launcher pre_exec 还原为纯 dup2+close，`FD_CLOEXEC` 改在 helper 的 exec 收尾段补设（`helper.rs` `close_inherited_fds_except` 之后、`exec_target` 之前）——helper 原注释本就假设该 fd 带 O_CLOEXEC。
- 真机暴露并修复的缺陷 ②（测试自身）：egress 用例放行清单写裸域名 `example.com`，`parse_allow_entry` 缺省端口为 443，而 probe 走 HTTP 80，`allows` 为精确匹配 → 代理回 403。修复：放行项改 `example.com:80`（`linux.rs` egress 测试）。
- 假绿教训：装配层被破坏时，正常路径用例全部 skip 假通过，只有断言错误内容的 `setup_injections` 说真话。安全域测试必须同时断言错误文本/副作用缺失，不能只看 ok。
- 另一个真机发现（dilu-core，非本 change 范畴）：`hooks::tests::hook_process_strips_sensitive_env` 在 Linux 并发负载下偶发 `spawn failed: Text file busy (os error 26)`（ETXTBSY）。**根因已定位（2026-12-26，Ubuntu 26.04 + 内核 7.0.0-48-generic 裸机）**：不是外部写者——内核 7.0 起 close() 后的 i_writecount 释放存在微秒级延迟，刚写完即 exec 的脚本会撞上自己写句柄的未落定释放。证据：竞速探针失败率随 spawn 前延迟衰减（0ns=2.8%、2µs=2.6%、20µs=2.3%、200µs=0%，15000 spawn/档）；ETXTBSY 时刻全 /proc 扫描无任何进程持有该脚本 fd（holders=[]）；tmpfs 与 ext4 均复现（通用内核行为）；单线程 python 探针不复现（迭代间隙毫秒级）。附带发现：内核 7.0 的 inotify 事件语义已变（write+close 只发 CREATE/CLOSE_N/ACCESS/ATTRIB，chmod 发 MODIFY），基于 inotify 的取证判据在本机不可靠。修复：`run_hook_process` 与沙箱 helper `exec_target`（crates/dilu-sandbox/src/helper.rs）对 ETXTBSY 各加单次 50ms 重试（仅此瞬态错误，其余仍立即 fail closed）；dilu-sandbox 连跑 10 轮、workspace 两轮全绿。
