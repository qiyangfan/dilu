# 设计：release-selfupdate

## D1：下载通道复用 ureq（系统 TLS）

`dilu update` 的 HTTP 客户端直接用 workspace 已有的 `ureq 2.12.1`（native-tls，
ADR-0011/0012 已定），不引入 `self_update` 等新 crate——一个依赖只为几十行下载逻辑
不划算，且 self_update 的签名校验面我们用不上（校验和比对已覆盖完整性；真实签名属
待确认项）。下载限流复用 provider 层已验证的模式：`take(MAX)` 限读，防止恶意/异常
响应撑爆内存。上限取 128 MiB（单二进制 release 产物的现实上界，provider 的 16 MiB
是 JSON 响应口径，不适用）。

## D2：目标域锁定与 URL 来源

资产 URL 只从 GitHub API 的 release JSON 里取 `browser_download_url`，且必须命中
`https://github.com/<owner>/<repo>/releases/download/` 前缀（重定向到
objects.githubusercontent.com 由 ureq 默认跟随，属 GitHub 固定行为）。owner/repo
编译期常量，不读环境变量、不接受 CLI 参数——没有用户可控输入进入 URL 构造，
与「目标域锁定」需求对应。

## D3：原子替换（Windows 约束）

替换顺序：下载到同目录临时名 → 校验和比对 → `rename(现二进制, 现二进制.bak)` →
`rename(临时, 现二进制)`。Windows 不允许替换运行中的 PE 文件，但允许 rename 走
`std::fs::rename`（Windows API 层是 MoveFileEx REPLACE_EXISTING，对正在运行的
exe，rename 本身通常可行——若失败则报错退出，不破坏现状，fail closed）。
`.bak` 只保留最近一份，成功后再覆盖旧 `.bak` 不额外处理。

## D4：平台三元组映射

release 产物名 = `dilu-<版本>-<三元组>`，三元组取 `std::env::consts::ARCH` 与
`std::env::consts::OS` 组装（`aarch64-apple-darwin` / `x86_64-unknown-linux-gnu` /
`x86_64-pc-windows-msvc`，Windows 产物带 `.exe`）。用常量组装而非 `TARGET` 编译期
变量的原因：同一份二进制逻辑在本地测试（host 目标）与 CI 产物上行为一致，测试不需要
cfg 分支。

## D5：release.yml 与门禁链的关系

release.yml 只由 `v*` tag 触发，不进 `make check`（GATES 口径：门禁是每次提交的
阻断面；发行是发布动作，且真实发布须 owner 逐次确认——宪法与冻结任务书一致）。
`make ci-lint` 覆盖 release.yml 的语法校验（actionlint 扫 `.github/workflows/*.yml`
全目录），保证 workflow 本身不会带病入库。

## D6：被否决的备选

- **self_update crate**：功能覆盖最多但引入约 20 个传递依赖（含 sign 生态），
  供应链面扩大，与本仓 deny 白名单纪律冲突；见 D1。
- **安装脚本（curl | sh）**：opencode 用过，但属于分发渠道而非自升级通道，
  需要真实域名与发布动作才能验证，属待确认项。
- **后台自动检查更新**：联网时机不可控，与「无遥测」立场冲突（proposal Non-goals）。

## 风险

- [Risk] GitHub API 未认证限流（60 req/h/IP）会挡住高频 update。→ update 是用户
  主动低频动作；限流时报错英文提示稍后再试，不做凭据注入（密钥红线 Article 3）。
- [Risk] Windows 运行中 exe 替换被 OS 拒绝。→ D3 的顺序已是最宽容做法；失败报错
  退出、现状完好，提示手动替换。
