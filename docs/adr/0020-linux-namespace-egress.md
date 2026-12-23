# ADR-0020：Linux 沙箱用用户命名空间与代理桥隔离网络和 Git 元数据

- 状态：已接受（2026-12-23）
- 取代：ADR-0005 中 Linux 仅靠 Landlock + seccomp 承担网络目标限制和 `.git` 只读隔离的部分
- 依据：宪法 Article 2 / Article 9；Codex Linux proxy-only bridge（`e23f1831c1812a563c56a1d818b198ed4e05f4d6`）；Anthropic sandbox-runtime Linux network namespace + proxy relay

## 背景

Landlock 的授权按目录层级累加。工作区写权限会覆盖其下 `.git`，子目录的只读规则不能收回已经授予的写权限。Landlock 的 `ConnectTcp` 只限制端口，不能验证目标 IP；只允许代理端口仍可被沙箱进程用来直连任意主机。

seccomp user-notification 需要读取被拦截进程的地址结构并代替原调用建立连接，涉及并发改写内存、文件描述符注入和进程权限。Seccomp 文档不建议用 `CONTINUE` 作安全裁决。这比隔离网络后只转发到代理更复杂，也增加了不必要的竞态面。

## 决策

1. Linux 命令在同一 `dilu` 可执行文件的隐藏 helper 模式中启动。helper 为每次命令创建 user、mount namespace；网络关闭时再创建 network namespace。父进程仍保持不受限。namespace、映射或挂载无法建立时，命令拒绝启动，不回退到旧的较弱策略。
2. mount namespace 设为 private。`.git` 目录在 namespace 内递归 bind mount 并设为只读；`.git` 为文件的 worktree 需解析到可验证的 Git 元数据目录并一并只读，无法安全验证时拒绝启动。Landlock 继续限制工作区以外的访问；只读挂载负责撤销 Landlock 无法撤销的 `.git` 写权限。
3. 网络关闭时创建只有 loopback 的 network namespace，且不授予目标命令网络管理能力。seccomp 只允许 `AF_UNIX`、`AF_INET`、`AF_INET6`；IP socket 仅允许 TCP stream，拒绝 `AF_VSOCK`、其他 socket 类型以及 `io_uring_setup`、`io_uring_enter`、`io_uring_register`；Landlock 只允许连接 namespace 内的固定 loopback relay 端口。
4. 配置了 `DILU_EGRESS_ALLOW` 时，主进程的现有 CONNECT 代理仍是唯一的域名、端口和 DNS 裁决者。一个位于 namespace 内的 loopback TCP relay 通过私有 Unix socket 连接主进程侧 bridge；bridge 再连接现有代理。目标命令只得到 relay 的代理环境变量，外部网络接口和路由不存在，不能绕过清单直连。空清单不启动 bridge，网络仍关闭。
5. helper 在 namespace 和只读挂载完成后收回全部 capabilities，并把自身 `exec` 成目标命令，使 `std::process::Child` 仍代表真实命令。relay 子进程设置父进程退出信号，随命令结束清理。helper 关闭继承的额外文件描述符；代理路径放在仅当前用户可访问的临时目录。
6. `network_enabled=true` 保留为显式全网许可路径；Linux 仍建立 mount namespace 保护 `.git`，但不建立隔离网络或代理限制。默认策略仍是网络关闭。

## 被否决的备选

- **Landlock 端口限制 + seccomp 继续直连**：端口相同的任意目标主机都能绕过域名清单；同时不能封住工作区下 `.git` 的写权限，拒绝。
- **seccomp user-notification 逐连接审查**：要安全读取目标进程内存并注入连接文件描述符，带来 TOCTOU、权限和生命周期复杂度；Seccomp 文档也不建议以 `CONTINUE` 作为安全裁决，拒绝。
- **依赖 bubblewrap / socat**：Codex 和 Anthropic 的做法成熟，但增加运行时可执行文件；与 ADR-0001 的单原生可执行文件发布形态冲突，拒绝。
- **nftables / iptables**：按目的地址过滤可行，但建立规则需要额外特权或主机防火墙代理，不满足普通用户启动且 fail-closed 的现有边界，拒绝。

## 后果与验证

- Linux 默认断网时至少要求 Landlock ABI V1、`mount_setattr`（Linux 5.12 起）与可用的 unprivileged user namespace；配置 egress 后还要求 Landlock ABI V4（Linux 6.7 起）处理 TCP 端口。缺少任何一项时返回明确错误；Ubuntu / AppArmor 配置若禁止 user namespace，Linux 命令会不可用，管理员需启用所需内核能力或采用后续 ADR 裁决的受管 helper。
- 新增的 FFI 只放在 `dilu-sandbox`，每块 unsafe 都有 SAFETY 注释。优先调用已锁定的 `libc` / Rust 标准库；不得增加 `bwrap`、`socat` 或代理服务依赖。
- Linux 主机验收须证明：工作区写入成功、`.git` 与其 worktree 元数据写入失败；代理允许的 CONNECT 成功；未列域名拒绝；同端口直连外部 IP 失败；空清单完全断网；关闭命令时 relay 同步退出；io_uring 和 VSOCK 不可用；namespace 任一准备步骤失败时目标命令从未执行。
- 当前开发主机是 macOS，Linux syscall 编译检查不等于 Linux 内核运行验收。Linux 主机测试未完成前，不得把相应验收写成通过。

## 翻转触发条件

- 目标 Linux 发行版普遍禁止 unprivileged user namespace，且不能通过主机策略启用时，重新评估受管特权 helper；在新 ADR 批准前继续 fail closed。
- namespace relay 发生可复现的隔离绕过，或内核接口无法在支持的最低内核版本安全实现递归只读挂载时，暂停 Linux 沙箱启用并新增 ADR 重新选型。
- 上游出现可静态链接进 Dilu、许可兼容且不增加额外运行时的成熟接口时，重新比较自研 FFI 与搬运实现。
