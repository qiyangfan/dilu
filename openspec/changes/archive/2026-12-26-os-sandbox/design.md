# 设计：OS 沙箱三平台

## D1 平台后端矩阵

| 平台 | 文件系统 | 网络 | 失败行为 |
|---|---|---|---|
| macOS | Seatbelt 动态 SBPL | 默认拒网；启用 egress 时仅连本机 CONNECT 代理 | `sandbox-exec` 缺失或策略失败则拒绝执行 |
| Linux | user/mount namespace、递归只读 `.git`、Landlock | 默认空 network namespace；启用 egress 时只经本地 relay 与 UDS bridge 到 `egress-proxy` | namespace、映射、挂载、Landlock 或 relay 准备失败则拒绝执行 |
| Windows | 无 OS 级围栏 | 无 OS 级围栏 | 应用层权限 + 明示弱警告 |

## D2 crate 形状

`SandboxPolicy` 保留显式传入的 `workspace`、`readonly_roots`、`network_enabled` 与 `network_open_port`，新增 Linux-only 的 `egress_socket_path: Option<PathBuf>`。`network_open_port` 在 Linux 代表 namespace 内固定 relay 端口；macOS 仍代表主进程代理端口。

`SandboxLauncher::launch(&self, command: &CommandSpec, policy: &SandboxPolicy) -> Result<Child, SandboxLaunchError>` 保持调用方式。Linux 启动器先运行同一 Dilu 可执行文件的隐藏 helper，等 helper 确认 namespace 与挂载完成后返回 `Child`；helper 最后直接 `exec` 目标命令，因此上层 `Child::kill` 仍终止实际命令。helper 启动协议有字节上限；路径用 Unix 原始字节传递，不把非 UTF-8 路径替换成有损文本。

## D3 macOS SBPL

沿用现有动态策略：`(deny default)`，仅放行执行链只读、工作区写入、`.git` 只读和必要系统调用。网络关闭时 deny network；启用 egress 时只允许本机代理端口。策略通过 `sandbox-exec -p` 传入，不落临时文件。

## D4 Linux namespace 与策略

1. **用户映射**：helper 进程先单线程运行，再 `unshare(CLONE_NEWUSER)`；写入单 UID/GID 映射，先把 `/proc/self/setgroups` 设为 `deny`；任何映射失败都停止。
2. **挂载隔离**：建立 mount namespace 并设为 private。拒绝 `.git` 符号链接；普通 `.git` 目录 bind mount 后用 `mount_setattr(AT_RECURSIVE, MOUNT_ATTR_RDONLY)` 递归只读。`.git` 文件型 worktree 只接受可验证的 `gitdir:` 目标；目标位于 workspace 内或可验证的祖先 Git 元数据目录时一并只读，否则 fail closed。
3. **网络隔离**：`network_enabled=false` 时建立 network namespace，不创建外部网卡或路由；只把 loopback 拉起。无 egress 时不启动 relay。配置 egress 时，在 namespace 内启动 Dilu relay，监听固定 loopback TCP 端口并经 UDS bridge 连主进程 CONNECT 代理。
4. **目标命令限制**：保留 Landlock 文件权限；有 relay 时仅放行 relay TCP 端口。seccomp 默认允许非网络 syscall，socket 规则只放行 AF_UNIX/AF_INET/AF_INET6，其中 IP 仅允许 TCP stream；明确拒绝其他 family、`io_uring_setup`、`io_uring_enter`、`io_uring_register`。`AF_VSOCK` 因 family 规则被拒。目标不继承额外 fd；helper 与 relay 收回 capabilities。
5. **生命周期**：relay 子进程设 `PR_SET_PDEATHSIG`，只活到目标进程退出；目标的 stdout/stderr 继承 launcher 管道。helper 在 exec 失败时终止并等待 relay。
6. **全网显式许可**：`network_enabled=true` 时不建 network namespace，不装网络 seccomp 过滤器；mount namespace 与 `.git` 只读仍然生效。这条路径不使用 egress allowlist。

所有 syscall FFI 集中于 `dilu-sandbox` Linux 模块，每块 unsafe 附 SAFETY 注释。`dilu-egress` 保持 `forbid(unsafe_code)`。

## D5 fail closed 与内核能力

默认断网路径要求 Landlock ABI V1、递归只读 `mount_setattr`（Linux 5.12 起）和可用的 user/mount/network namespace。启用 egress 时还需要 Landlock ABI V4 的 TCP 端口规则（Linux 6.7 起）。内核回移版本以运行时能力探测为准；任何能力缺失都返回 `Unsupported` / `Setup`，绝不落回原来的端口直连策略。

Ubuntu / AppArmor 若禁止 unprivileged user namespace，Linux 沙箱命令会报明确错误。当前不提供特权 helper 或 bwrap 回退。

## D6 测试先行与验收

- 单元测试：helper 请求字节保真与上限、`.git` 形态校验、seccomp syscall 规则、bridge 生命周期。
- Linux 主机集成测试：workspace 写入成功；`.git` 与 worktree Git 元数据写入失败；无 egress 时 loopback 外连接失败；经 relay 的放行 CONNECT 成功；同端口外部 IP 直连失败；user namespace 或只读挂载失败时目标命令从未执行；关闭目标后 relay 退出。
- 非 Linux 主机只能交叉编译 Linux cfg，不能把它记作 Linux 内核验收。macOS 继续运行 Seatbelt 真机测试。

## D7 BashTool 接线

ToolContext、AgentLoop 与同步/后台子代理都沿用同一个 `SandboxLauncher`。sandbox 未启用时保持现有路径；启用时 `SandboxLaunchError` 作为命令启动失败返回，不伪装成功。
