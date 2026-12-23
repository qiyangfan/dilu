# egress-proxy Specification

## Purpose

进程级网络出口代理：子进程与 agent 自身的对外连接默认拒绝、按域名放行、
放行后才解析 DNS，且不依赖环境变量（防劫持）。Linux 侧用 namespace + relay
实现（ADR-0020）。安全面 fail closed：放行表之外的一切出口一律拒绝，
放行规则由项目配置显式声明。

## Requirements

### Requirement: 默认拒绝

出口代理 SHALL 对未列入放行清单的目标一律拒绝 CONNECT 请求，返回 403 并关闭隧道；被拒目标 SHALL NOT 产生任何 DNS 查询。

#### Scenario: 无放行清单时全部拒绝
- **WHEN** 放行清单为空，客户端发起 `CONNECT any.host:443`
- **THEN** 代理返回 403，不建立隧道，不发起任何 DNS 查询

#### Scenario: 未放行域名拒绝
- **WHEN** 放行清单仅含 `api.example.com`，客户端请求 `CONNECT evil.com:443`
- **THEN** 代理返回 403，不建立隧道，不发起 DNS 查询

### Requirement: 放行后才解析 DNS

DNS 解析 SHALL 只发生在域名通过放行判定之后；被拒绝的请求 SHALL NOT 产生 DNS 查询。

#### Scenario: 放行域名先判后解
- **WHEN** 放行清单含 `api.example.com`，客户端请求 `CONNECT api.example.com:443`
- **THEN** 代理先做精确域名匹配，匹配通过后才调用 resolver 解析并连接解析出的地址

#### Scenario: 拒绝路径零 DNS
- **WHEN** 请求目标不在放行清单
- **THEN** 注入的 resolver 记录的查询次数为 0

### Requirement: 精确域名匹配

放行清单 SHALL 按精确域名（大小写不敏感、去尾部点）匹配，SHALL 支持 `host:port` 限定端口；未限定端口时 SHALL 仅允许 443。

#### Scenario: 端口限定
- **WHEN** 放行项为 `api.example.com:8443`，客户端请求 `CONNECT api.example.com:443`
- **THEN** 拒绝（端口不匹配）

### Requirement: 不依赖环境变量

代理配置 SHALL 只来自显式清单（`DILU_EGRESS_ALLOW`），SHALL NOT 读取 `HTTP_PROXY`、
`HTTPS_PROXY`、`ALL_PROXY`、`NO_PROXY` 等环境变量。

#### Scenario: 环境变量不影响行为
- **WHEN** 环境中存在 `HTTPS_PROXY=http://attacker:8080`
- **THEN** 代理行为与无该变量时完全一致

### Requirement: 沙箱联动唯一开口

出口代理启用时，macOS 沙箱 SHALL 仅放行到 loopback 代理端口。Linux SHALL 将命令放入无外部接口和路由的独立 network namespace；namespace 内只能连接固定 loopback relay，relay 通过权限 0700 私有目录中的 Unix socket 连到主进程 CONNECT 代理。CONNECT 代理仍是域名、端口与 DNS 的唯一裁决者。代理未配置或任一 bridge/relay/namespace 步骤失败时，命令 SHALL 不执行；不得回退到端口级直连策略。

#### Scenario: Linux 只能经 relay 访问已放行目标
- **WHEN** Linux 沙箱启用且目标域名在放行清单
- **THEN** CONNECT 经 namespace relay 和 Unix socket 到达主进程代理，代理完成精确匹配后才解析 DNS并建立隧道

#### Scenario: Linux 同端口直连外网仍被拒绝
- **WHEN** 沙箱进程尝试直连一个放行端口上的外部 IP
- **THEN** network namespace 无外部接口或路由，连接失败

#### Scenario: 代理或 bridge 不可用时拒绝启动
- **WHEN** egress 已配置但代理、bridge、namespace 或 relay 任一项未准备好
- **THEN** 目标命令不执行，且不回退到无隔离的进程启动
