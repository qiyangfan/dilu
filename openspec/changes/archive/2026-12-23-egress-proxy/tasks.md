# 任务：进程级网络出口代理

## 1. 测试先行（红）
- [x] 1.1 `crates/dilu-egress`：EgressProxy 绑定/端口获取先红（E0433）
- [x] 1.2 默认拒绝（空清单 403）+ 拒绝路径零 DNS（注入 resolver 计数）先红
- [x] 1.3 放行域名隧道建立（真实 loopback 双向字节）+ 端口限定语义先红
- [x] 1.4 host Unix socket bridge 双向转发先红；临时目录非当前用户不可进入
- [x] 1.5 namespace relay TCP↔UDS 双向转发先红；bridge/relay 关闭时连接失败

## 2. 实现（绿）
- [x] 2.1 crate 骨架：EgressProxy::spawn(allowlist, resolver) -> 代理句柄（端口 + 停止）
- [x] 2.2 CONNECT 裁决：精确域名/端口匹配 → resolver → 隧道转发；拒绝路径零 DNS
- [x] 2.3 config：`DILU_EGRESS_ALLOW` 解析（空 = 空清单，不报错）
- [x] 2.4 沙箱联动：default_policy(egress: Option<u16>)；SBPL/seccomp 仅开口 127.0.0.1:port
- [x] 2.5 RuntimeBackend 接线：配置驱动启动代理 + 策略注入；环境减法剥除 *PROXY 变量
- [x] 2.6 deny.toml/lockfile 确认（零新依赖则记录「未新增」）
- [x] 2.7 主进程 Unix socket bridge：私有临时目录、只接本机代理、双向 relay、可停止并清理
- [x] 2.8 同一可执行文件的 namespace TCP relay helper：固定 loopback 端口、只连 UDS、父进程退出即结束
- [x] 2.9 RuntimeBackend 只在有效 allowlist + sandbox 配置下持有代理/bridge，并把 socket path 交给 Linux helper

## 3. 验证与收尾
- [x] 3.1 clippy -D warnings + fmt + 全量测试
- [x] 3.2 独立评审（fresh reviewer）：DNS 时机、环境变量无关、Linux namespace/UDS relay 无直连绕过、bridge 生命周期（2026-12-23 只读 scout）：全部通过；2 条 P1——「egress 组件失败时降级断网沙箱继续执行」与「未剥离继承代理环境变量/NO_PROXY 绕开审计口径」，另 6 条 P2（bridge 目录残留、relay 端口 TOCTOU 注释口径、CONNECT 无超时、DNS rebinding、探活线程泄漏等）。
- [x] 3.3 P1 两条均已修复：runtime.rs egress 组装段全部失败路径改 `?` 返回错误（命令不执行，不降级）；SandboxSpawnAdapter 注入前剥离 HTTP(S)_PROXY/ALL_PROXY/NO_PROXY/*_PROXY；6 条 P2 记录级结论随最终报告。Linux 主机验证与归档回写与 os-sandbox 3.4 同批，待 Linux 内核运行验证（外部阻塞同源）。strict 校验 OpenSpec 已过（2026-12-23 valid）。
