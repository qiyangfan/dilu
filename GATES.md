# 门禁（GATES）

> 与 Makefile / AGENTS.md / `.github/workflows/` 同源单源。口径：
> **只有阻断才算门禁**（continue-on-error、只报告不失败、`|| true` 一律不算）；
> **阈值先实测基线，向下取整，只升不降**；**抑制必须可审计**（原因/负责人/到期日，禁全局豁免）；
> **前置工具缺失时报错并给安装提示，不静默跳过**；**每道门禁必须红过一次才算验证**（负向验收）。

## 门禁总表

| # | 门禁 | 命令 | 阻断面 | 负向验收 |
|---|---|---|---|---|
| 1 | 格式 | `make fmt`（cargo fmt --all --check） | 本地 + CI | ✅ 已验红（2026-12-22，坏格式注入 exit 1） |
| 2 | 静态检查 | `make lint`（clippy -D warnings；unwrap/expect deny） | 本地 + CI | ✅ 已验红（2026-12-22，unwrap 注入出 2 个 error） |
| 3 | 测试 | `make test`（cargo test --workspace --locked） | 本地 + CI | ✅ 已验红（2026-12-22，断言反转 1 failed，还原后绿） |
| 4 | 供应链 | `make deny`（cargo-deny：许可证白名单 + RustSec + 来源） | 本地 + CI | ✅ 已验红 + 绿（2026-12-22：ureq 3.5.2 的 CDLA 根证书许可被拒；改用白名单内的 ureq 2.12.1 后通过；再加入 cap-std 4.0.3、sha2 0.11.3、ratatui 0.30.2 与 crossterm 0.29.0 后 `cargo deny check` 仍通过；MIT 已在许可白名单中。2026-12-28：4 组上游重复版本在 deny.toml 精确豁免，4 个未命中许可证项已移除，`cargo deny check` 无警告） |
| 5 | 密钥泄露 | `make secrets`（gitleaks 扫工作区）/ security.yml 扫全历史 | 本地 + CI | ✅ 已验红（2026-12-22，随机令牌注入 exit 1，清理后绿） |
| 6 | 文档死链 | `make doclink`（scripts/linkcheck.py） | 本地 + CI | ✅ 已验红（2026-12-22，注入死链 exit 1；顺带抓到真死链一处） |
| 7 | 规格校验 | `make spec-check`（openspec validate --all --strict） | 本地 + CI | 绿已验（空仓 exit 0）；⬜ 红待首个含缺陷 change |
| 8 | workflow 语法 | `make ci-lint`（actionlint） | 本地 + CI | ✅ 已验红（2026-12-22，坏 YAML 注入 exit 1） |
| 9 | 工具文档强校验 | `make tool-docs`（dilu tool-docs check：生成器真启动插件读运行时定义，与 docs/tools.md 逐字节比对；ADR-0016） | 本地 + CI | ✅ 已验红（2026-12-23，描述篡改注入报 drifted for 'background_status' exit 1，复原后绿；红绿实录见 openspec/changes/plugin-docs/red-record.md） |
| 10 | CI 全量 | ci.yml `gate` job（1–4、6–9） | GitHub 阻断 | ⬜ 待首推后实跑 |
| 11 | 安全扫描 | security.yml：gitleaks 全历史 + CodeQL（Rust） | GitHub 阻断 | ⬜ 待首推后实跑 |

**首推后动作**：设分支保护，把 ci.yml 与 security.yml 的全部 job 设为 required check
（QUALITY-BASELINE 口径：红灯必须拦合并，否则是纸面门禁）。

## 操作备注

- gitleaks 默认规则命中 AKIA / ghp_ 等模式；`EXAMPLE` 字样的示例令牌在豁免表里，
  负向测试必须用随机令牌，不能用 AWS 文档示例值。
- `gitleaks detect` 默认只扫 git 历史；工作区扫描要 `--no-git`（本地 make secrets 已带，
  全历史由 security.yml 的 fetch-depth: 0 承担，两边不重复）。
- rustfmt/clippy 只编译 mod 树内文件：负向测试要改 mod 树内的文件，放 src/ 下的孤儿 .rs 不会红。

## 阈值台账（空表纪律：先测基线，再定阈值，向下取整，只升不降）

| 阈值 | 现值 | 基线依据 | 备注 |
|---|---|---|---|
| 覆盖率下限 | 未设 | — | M0 首个真实模块实测基线后落此表（向下取整） |
| MSRV | 1.98（根 Cargo.toml rust-version，2026-12 立项时 stable） | 立项时钉版 | 降 MSRV 须 ADR；只升不降 |
| clippy | 默认 lint 全量 -D warnings；unwrap/expect deny | 家族口径（liannu 同款） | 根 Cargo.toml workspace.lints |
| RustSec/yanked 依赖 | 0（deny 即红） | cargo-deny 默认 | deny.toml |

## 明确不装（何时引入有触发条件，不预铺）

| 能力 | 引入触发条件 |
|---|---|
| 覆盖率门禁 | M0 首个真实模块有实测基线（向下取整进台账） |
| 变异测试（mutants-in-diff） | M1 后，权限/压缩引擎成型时 |
| jscpd 重复代码 / size-limit | 二进制体积成为卖点或出现回归事实 |
| markdownlint / yamllint | 工具可用时进 CI（当前本机未装，装后按负向验收流程补红） |
| commitcheck 提交格式脚本 | 提交格式出现漂移事实后 |
| golden set / 评测基线进 CI | M0 退出判据的效率基准跑通后 |
