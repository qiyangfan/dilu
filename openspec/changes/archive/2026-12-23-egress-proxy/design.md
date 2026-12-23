# 设计：进程级网络出口代理

## D1 形态：主进程 CONNECT 代理与 Linux namespace relay

主进程继续在 `127.0.0.1:0` 启动 CONNECT 代理，代理保有唯一域名/端口/DNS 裁决权。macOS Seatbelt 直接只放行该 loopback 端口。

Linux 在同一 `dilu` 可执行文件的隐藏 sandbox helper 内创建 network namespace。namespace 只有 loopback；配置 egress 时启动一个固定端口 TCP relay，relay 通过私有 Unix socket 接到主进程侧 bridge，再转发到 CONNECT 代理。没有代理或 bridge 时不启动 relay，network namespace 没有外部路由。

主进程侧 bridge 的 socket 文件位于随机临时目录，目录权限 0700；bridge 只连本机代理。namespace relay 与目标命令由 helper 创建，relay 设置父进程退出信号。目标进程退出时 bridge 线程和 relay 一并停止。

被否决备选：
- seccomp user-notification 直接审查 `connect` 地址：需要跨进程读指针、注入 fd，带来 TOCTOU 与 fd 生命周期问题；
- `bwrap` / `socat`：成熟，但增加外部运行时，不符合 ADR-0001 单可执行文件；
- 仅用 Landlock `ConnectTcp(proxy_port)`：同端口任意外部主机仍可绕过域名清单。

## D2 DNS 时机与校验

精确域名与端口匹配通过后才调用 resolver（`Resolver` 可注入测试）。解析结果直接用于连接，不做二次过滤；私网地址是否可访问由显式放行清单承接。

拒绝路径不调用 resolver。network namespace 是额外的绕过边界：被沙箱命令不能直接连外网，即使它尝试连一个获准端口，也没有外部接口或路由。

## D3 沙箱联动

- macOS：Seatbelt 只放行 `127.0.0.1:<proxy_port>`。
- Linux：Landlock 只放行到 namespace relay 固定 loopback 端口；network namespace 不配置外部接口；seccomp 限制 socket family/type 并拒绝 io_uring 与 VSOCK；bridge 通过 UDS 到达主进程代理。
- 未配置清单：不启动代理 bridge，Linux network namespace 仍断网。
- namespace、mount、socket bridge 或 relay 任一步失败：目标命令不执行，不回退到较弱策略。

`network_enabled=true` 是既有显式全网许可路径，不使用 egress allowlist；Linux 仍通过 mount namespace 保护 `.git`。

## D4 配置

`DILU_EGRESS_ALLOW=api.anthropic.com,generativelanguage.googleapis.com:443,...`，逗号分隔、精确域名匹配。空/未设 = 空清单。代理仍只由 RuntimeBackend 在显式 sandbox egress 场景组装。

Linux namespace relay 只接受本机 CONNECT 流并经 UDS 送到既有代理；不得直接解析 DNS、创建外网 TCP 连接或读取 `HTTP_PROXY` 等环境变量。目标命令收到的代理变量全部指向 namespace 内 relay，`NO_PROXY` 置空，避免客户端因继承环境绕开 relay。

## D5 凭证与依赖

代理和 bridge 不持有模型凭证；TLS 仍由目标客户端与上游端到端建立。主进程的 CONNECT 代理读取显式清单，不读取外部 proxy 环境变量。Linux relay 只获取私有 socket 路径与固定端口。

使用标准库 Unix socket、当前已锁定的 `tempfile` 与 `libc`；不增加外部代理服务或额外可执行文件。新增的 Linux unsafe 仅放在 `dilu-sandbox`，逐块添加 SAFETY 注释并按 ADR-0020 验收。
