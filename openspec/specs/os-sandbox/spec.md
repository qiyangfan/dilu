# os-sandbox Specification

## Purpose

os-sandbox 提供 OS 级命令执行隔离：把不可信命令（bash 工具、hook、后台任务）关进三平台原生沙箱——macOS Seatbelt 动态 SBPL、Linux unprivileged userns + Landlock + seccomp + namespace egress relay（ADR-0020）、Windows 受限令牌简版——并明示各平台弱点。默认策略为工作区可写、系统执行链只读、Git 元数据只读、网络关闭；调用方显式传策略，沙箱层不读用户配置。安全面 fail closed：装配任一步失败即拒绝启动且目标不执行。行为契约依据 ADR-0005（工期裁剪与显式豁免见需求内偏差条目）。

## Requirements

### Requirement: 沙箱默认策略

命令在沙箱内执行时，默认策略 SHALL 是：工作区可写；系统执行链只读；`.git` 和可验证的 worktree Git 元数据只读；网络关闭；未授予的路径拒绝访问。调用方 SHALL 显式传入策略，沙箱层不读取用户配置文件。

已知偏差（ADR-0005 工期裁剪，显式豁免）：macOS 读面首版放行全树（`file-read* subpath "/"`，dyld/共享缓存/编译链需要），即「未授予的路径拒绝访问」在 macOS 首版仅约束写面与网络，不约束读面；后续版本收敛到最小读集。

#### Scenario: 默认策略拒绝工作区外写入

- **WHEN** 沙箱内命令尝试写工作区之外的路径
- **THEN** 写入失败，命令不能因越权写入而成功

#### Scenario: 默认策略拒绝网络

- **WHEN** 网络未显式开启且未配置有效 egress
- **THEN** Linux 命令处于没有外部接口或路由的 network namespace，macOS 命令受 Seatbelt 网络规则限制；外部 TCP 连接失败

### Requirement: Linux `.git` 只读挂载

Linux SHALL 在隔离的 mount namespace 中把 `.git` 目录递归 bind mount 并设为只读。若 `.git` 是 worktree 指针文件，其 Git 元数据目录也 SHALL 只读。沙箱 SHALL 同时保留 Landlock；任何目标无法安全验证或挂载失败时 SHALL 拒绝启动命令。

#### Scenario: 工作区可写而 `.git` 不可写

- **WHEN** 命令尝试在工作区内创建文件并修改 `.git` 中的文件
- **THEN** 工作区文件创建成功，`.git` 修改失败

#### Scenario: 恶意 `.git` 路径拒绝执行

- **WHEN** `.git` 是符号链接或 worktree 指针指向无法验证的目录
- **THEN** 沙箱拒绝启动目标命令

### Requirement: Linux 网络出口不可绕过

Linux 网络关闭时 SHALL 建立独立 network namespace。namespace 不得有外部网卡或路由；默认不得建立外部连接。启用 egress 时，目标命令只能连接 namespace 内固定 loopback relay；relay 通过私有 Unix socket 到主进程 CONNECT 代理。代理 SHALL 继续按精确域名和端口裁决，并且仅在放行后解析 DNS。seccomp SHALL 阻止非 TCP IP socket、AF_VSOCK 和 io_uring 网络绕过入口。无法建立 namespace、relay、bridge 或 Landlock 规则时 SHALL 拒绝执行，不得回退到仅按端口限制的网络策略。

#### Scenario: 放行连接经主进程代理

- **WHEN** Linux 沙箱配置了 egress，命令请求放行清单中的域名
- **THEN** CONNECT 经 loopback relay、私有 UDS bridge 到达主进程代理，代理匹配通过后才解析 DNS并建立隧道

#### Scenario: 相同端口直连外部 IP 被拒

- **WHEN** Linux 沙箱命令绕过代理并直连一个放行端口上的外部 IP
- **THEN** network namespace 没有到外部网络的接口或路由，连接失败

#### Scenario: egress 关闭时完全断网

- **WHEN** Linux 沙箱未配置 egress
- **THEN** 不启动 relay/bridge，命令无法通过代理访问网络

#### Scenario: namespace 或桥接准备失败

- **WHEN** user namespace、UID/GID 映射、mount、network namespace、bridge 或 relay 任一准备步骤失败
- **THEN** 目标命令不执行，调用方收到明确的沙箱错误

### Requirement: 平台后端与降级

macOS SHALL 使用动态生成的 Seatbelt 策略；Linux SHALL 使用 user/mount namespace、Landlock 与 seccomp，并按本规格保护 `.git` 和默认网络边界；Windows 首版 SHALL 降级为仅应用层权限，并附明示弱警告。内核或系统不支持所需隔离机制时 SHALL fail closed。

#### Scenario: Linux 缺少 namespace 或 Landlock 能力

- **WHEN** 系统禁止 unprivileged user namespace、Landlock 规则未完整启用或递归只读挂载失败
- **THEN** 命令不执行，返回明确错误；不回退到无沙箱或仅端口级限制

#### Scenario: Windows 明示降级

- **WHEN** 在 Windows 上执行沙箱命令
- **THEN** 命令以应用层权限执行，并输出 OS 级沙箱未启用的警告

### Requirement: unsafe 集中与 SAFETY 注释

全部新增 unsafe SHALL 集中在 `dilu-sandbox` crate 内，逐块携带 SAFETY 注释说明 syscall 参数和进程边界不变量；其他 crate 不得为沙箱目的新增 unsafe。

#### Scenario: 沙箱 crate 外无 unsafe 增量

- **WHEN** 检查本次变更涉及的非沙箱 crate
- **THEN** 无新增 unsafe 块

### Requirement: 策略显式传入与 BashTool 接线

`bash` 工具 SHALL 经 `ToolContext` 使用可选 `SandboxLauncher`。注入启动器后命令必须经沙箱执行；未注入时保持既有路径。沙箱失败 SHALL 以错误呈现，不得伪装成命令成功。

#### Scenario: 注入启动器后命令走沙箱

- **WHEN** RuntimeBackend 注入 SandboxLauncher 且模型调用 bash
- **THEN** 子进程经沙箱启动器执行，成功路径与直连执行结果等价
