# 红记录：进程级网络出口代理

日期：2026-12-23（安全域，测试先行）

## 红阶段证据

实现前先写测试（tasks 1.1–1.3），类型未存在时编译失败即红：

```
error[E0433]: failed to resolve: could not find `EgressProxy` in `dilu_egress`
```

## 绿阶段证据

- `cargo test -p dilu-egress`：6/6 通过（空清单默认拒绝且零 DNS、未放行域名拒绝
  且零 DNS、放行域名先判后解且隧道双向回声、端口不匹配拒绝、清单解析归一化、
  环境变量无关行为断言）。
- `cargo test -p dilu-sandbox`：SBPL 策略断言含 `network_open_port` 开口行、
  其余网络仍 deny。
- 真实隧道：回声上游经 CONNECT 隧道字节往返相等。
- 发现并修复真实缺陷：macOS/BSD 上 accept 出的 socket 继承 listener 非阻塞标志，
  pump 线程 `io::copy` 立即 `WouldBlock` 断链——accept 后恢复阻塞式修复（诊断过程
  见提交历史；此缺陷单测稳定复现后修复转绿）。

## Linux 内核真机绿证据（2026-12-23，Docker rust:1-bookworm + userns）

- `cargo test -p dilu-egress --locked`：12 通过 0 失败，含 host bridge 双向转发
  （`bridge_tunnels_connect_bidirectionally`）、bridge 私有目录权限、停止后拒新连接、
  namespace relay TCP↔UDS 双向转发、缺 bridge socket 时连接失败。
- 沙箱 e2e（dilu-sandbox 11 通过）覆盖 helper 全链：userns → mount ns → .git 只读
  → net ns → relay fork → Landlock/seccomp → capdrop → exec；断网模式子进程真内核断网。
- 1.4/1.5 红测试已绿（bridge/relay 双向转发、关闭失败路径）；直连外部 IP 绕过断言
  需有外网 Linux 主机，记外部阻塞。
