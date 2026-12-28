# ADR-0026：provider 使用 ureq 3 与 native-tls-no-default 系统证书校验

- 状态：已接受（2026-12-27）
- 取代：ADR-0012（ureq 2.12.1 精确锁版）
- 依据：98dcb20（2026-12-26）实际翻转已在代码落地但未走 ADR 流程，本篇补记决策链；背景是 ureq 2.12.1 的 `native-tls` 依赖链在后续锁版复检中被 `cargo deny` 判入 `CDLA-Permissive-2.0` 许可墙（0012 依据所述的规避路径随上游依赖图变动失效）。

## 决策

使用精确版本 `ureq` 3.6.0，关闭默认特性，只启用 `json` 与 `native-tls-no-default`；TLS 走 `TlsProvider::NativeTls` + `RootCerts::PlatformVerifier`（操作系统证书库），不引入任何根证书包。请求超时配置 connect / per-read / send-body 分相位预算，另设整次请求全局预算（本仓补齐，见 http.rs）。保留同步 HTTP 传输与项目自有协议适配器；认证请求关闭重定向。

## 理由

- 许可墙根因：默认特性会带入受限许可的根证书包，`native-tls-no-default` 只接系统证书库，从依赖图上移除该包（deny.toml 白名单不放宽，宪法红线口径不变）。
- 0012 曾以「特性被上游标 unstable」否决本方案；3.6.0 中该特性已随 ureq 3 正式发布线稳定，且真机四协议契约测试与 macOS/Linux CI 全绿，否决理由不再成立。
- 系统 TLS 口径延续 0011 的信任库责任边界：不自带证书更新义务。

## 被否决的备选

- **切回 ureq 2**：回到许可墙（同 0012 后期锁版复检结论），且需重写 3.x 已验证的 agent 配置面。
- **允许 CDLA 根证书包**：放宽供应链门禁，违宪（红线不因便利放宽）。
- **rustls + webpki**：许可与自带根证书责任同被否决口径。

## 翻转触发条件

- `native-tls-no-default` 在后续 ureq 版本被移除或退回 unstable → 重新评估传输方案，优先仍满足「无根证书包 + 系统证书库」的组合。
- 某平台系统证书库/系统 TLS 不可用且无 workaround → 以真实构建证据重选，不放宽许可门禁。

## 后果

- ureq 3 与 2 的 API 不兼容已一次性迁移完成（http.rs / selfupdate.rs）；后续升级沿精确锁版 + 契约测试纪律。
- 分相位超时挡不住慢滴流；整次全局预算为本 ADR 明示要求（ADR-0010「有限整次超时」语义在 3.x 的落地形态）。
