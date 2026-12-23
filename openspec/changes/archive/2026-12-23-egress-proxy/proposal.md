# 提案：进程级网络出口代理（egress-proxy）

## 为什么

宪法 Article 2 安全面 fail closed、ROADMAP M2「进程级网络出口代理」要求：沙箱内进程
默认无网络；确需联网的工具（如 provider API、web 检索）必须经过一个由 harness 完全
控制的出口，做到「默认拒绝、按域名放行、放行后才解析 DNS、不依赖环境变量」。
OS 沙箱（os-sandbox change）把网络整体拒绝，本 change 提供唯一的受控开口。

## 变更内容

1. 新增 `crates/dilu-egress`：进程内 HTTP CONNECT 代理（loopback 监听），
   按放行清单裁决目标域名；DNS 在放行判定之后才解析（防 DNS 先行泄露/绕过）；
   解析结果校验（拒绝解析到链路本地/环回以外的私网地址当策略要求时）按最小实现取舍。
2. 放行清单来自配置（`DILU_EGRESS_ALLOW`，逗号分隔域名，精确匹配；不含通配符——
   通配符属放大面，本轮不做并记录为 Non-goal）。
3. `dilu-sandbox` 联动：macOS 仅放行本机 CONNECT 代理；Linux 使用独立 network namespace，namespace 内只能连本地 relay，relay 经私有 Unix socket 到主进程代理；未配置代理或桥接不可用时保持断网并拒绝启动。Linux 的目标域名裁决始终由本 crate 的 CONNECT 代理执行。
4. 代理凭证与配置一律走显式参数/配置文件，不读 `HTTP(S)_PROXY` 等环境变量。

## Non-goals

- 不做通配符域名、正则放行（放大面；先精确匹配）。
- 不做 SOCKS/透明代理形态；仅 HTTP CONNECT（provider/web 工具均为 HTTPS over CONNECT）。
- 不做流量内容审计（审计事件流 change 承接「连接级」事件，不做载荷）。
- Windows 沙箱本就降级（无 OS 网络隔离），本代理在 Windows 上仍可独立运行
  （应用层默认拒绝语义由工具层遵守），但进程级强制不可达——诚实记录为平台限制。

## 影响面

- 新 crate `dilu-egress`；`dilu-sandbox` 策略生成函数新增一个可选参数；
- `RuntimeBackend` 组装时按配置启动 CONNECT 代理；macOS 直接接本机端口，Linux 启动受限 Unix socket bridge，并把 socket 路径交给同一可执行文件的 sandbox helper；环境减法继续剥除外部代理变量。

## 验收口径

- 默认（无放行清单）：CONNECT 任意目标被拒；
- 放行 `api.example.com`：仅该域名可建隧道，其余域名被拒；
- DNS 时机：拒绝路径上零 DNS 查询（用可注入 resolver 断言）；
- 环境变量无关：设置/不设置 `HTTPS_PROXY` 行为一致；
- 沙箱联动：macOS 策略只允许 loopback 代理端口；Linux 命令只能在无外部接口的 network namespace 中连接内部 relay，relay 通过权限为 0700 的私有目录中的 Unix socket 连到主进程代理；真实 Linux 子进程通过代理访问放行域名成功、同端口直连外部 IP 失败。
