# 提案：OS 沙箱三平台（macOS Seatbelt / Linux namespaces / Windows 简版）

## Why

M1 的 bash 执行只有应用层三档权限；命令一旦获准运行，仍可能读写全盘或直连网络。宪法 Article 2 要求安全面 fail closed。M2 用户明确要求 `.git` 只读挂载和按目标地址限制 Linux 出口；ADR-0020 裁决 Linux 使用用户、挂载、网络命名空间与代理桥，取代 Landlock 按端口放行的旧做法。

## What Changes

- `dilu-sandbox` 保留统一 `SandboxPolicy` / `SandboxLauncher`，继续只从调用方接收策略。
- macOS 继续使用动态 Seatbelt SBPL；启用 egress 时只允许连本机 CONNECT 代理。
- Linux 在同一个 Dilu 可执行文件的隐藏 helper 模式中建立 user/mount namespace；默认断网时再建立 network namespace。`.git` 递归只读挂载；Landlock 继续管文件访问，seccomp 限制 socket 并封锁 io_uring/VSOCK。配置 egress 时只允许 namespace 内 relay 经私有 UDS bridge 到 `egress-proxy`；代理仍负责域名匹配和 DNS。任何 namespace、映射、挂载或 relay 失败都拒绝执行。
- Linux 目标命令不继承 helper capabilities 或额外文件描述符；helper 用 `exec` 直接成为目标进程，保留现有 Child 的终止语义。
- Windows 首版继续只用应用层权限，并明示没有 OS 级围栏。
- Linux 需要内核 Landlock ABI V4、递归只读 mount API，以及可用的 unprivileged user namespace。发行版或 AppArmor 禁止 user namespace 时，命令明确报错；不回退到较弱的旧策略。
- 只使用仓库已有的 `libc`、Serde、`serde_json`、`tempfile` 依赖版本；不依赖 `bwrap`、`socat` 或其他外部 helper 可执行文件。

## Capabilities

### 新能力域
- `os-sandbox`：命令执行的 OS 级围栏、默认值安全和平台降级语义。

## Impact

- Linux 沙箱启动改为主进程 → 内部 helper → namespace relay + 目标命令；macOS 行为保持现有 Seatbelt 路径。
- `SandboxPolicy` 增加 Linux relay socket 配置；`dilu-egress` 增加安全 UDS bridge。
- 现有未启用沙箱的命令路径保持不变；启用 Linux 沙箱但 namespace 不可用时，命令会失败关闭。
- 安全域测试先红后绿；Linux syscall 交叉编译通过不代表 Linux 内核运行验收通过。

## Non-goals

- 不重复实现 CONNECT 解析、域名 allowlist 或 DNS 裁决；这些由 `egress-proxy` change 承担。
- 不做「默认不可读全盘」的完整权限差异化策略层（ADR-0005 单列工期）。
- 不做凭据掩码/注入或 MCP 服务器沙箱化。
- Windows 不做受限令牌真实实现；升档需新 ADR。
