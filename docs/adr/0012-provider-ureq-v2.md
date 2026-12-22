# ADR-0012：provider 使用 ureq 2 与系统 TLS

- 状态：已接受（2026-12-22）
- 取代：ADR-0010 的 ureq 主版本和 ADR-0011 的 ureq 3 TLS 配置
- 依据：ureq 3.5.2 的 rustls 与 native-tls 特性都会带入 `CDLA-Permissive-2.0` 根证书包；该许可不在 `deny.toml` 白名单内，且本轮禁止修改白名单。ureq 2.12.1 的 `native-tls` 特性直接使用系统证书库，不需要该根证书包。

## 决策

使用精确版本 `ureq` 2.12.1，关闭默认特性，只启用 `json` 和 `native-tls`；直接依赖 `native-tls`，由 `AgentBuilder::tls_connector` 配置系统 TLS。认证请求关闭重定向，网络请求设置有限读写超时。保留同步 HTTP 传输和项目自有协议适配器。

## 理由

该组合避开许可未获白名单许可的根证书包，也不依赖 ureq 3 的 unstable `native-tls-no-default` 特性。平台 TLS 使用操作系统维护的信任库，减少自带证书更新责任。2.x 与 3.x 公开 API 不同，精确锁版和契约测试可降低维护风险。

## 被否决的备选

- **ureq 3.5.2 + `native-tls-no-default`**：可以移除受限许可的根证书包，但该特性被上游标为 unstable。
- **允许 CDLA 根证书包**：会放宽现有供应链门禁，本轮禁止。
- **继续使用 rustls 内置根证书**：`cargo deny check` 明确拒绝其许可。

## 翻转触发条件

- ureq 2.12.1 出现无法在本项目 Rust 版本或平台上解决的安全问题，或适配器实现遇到无法处理的协议限制 → 重新评估受许可门禁允许的传输方案，并维持 `cargo deny check` 全绿。
- M1 三平台实装验证发现某平台的系统 TLS 或系统库不可用 → 以真实构建和运行证据重选方案；不得通过放宽许可门禁解决。

## 后果

- 使用同步 HTTP I/O；调用方需要把网络调用放在界面事件循环之外。
- Linux 目标可能依赖系统 OpenSSL；单一可执行文件发行要求必须通过实际产物验证。
- 上游依赖已精确锁定，升级必须重新检查 API、许可证和安全公告。
