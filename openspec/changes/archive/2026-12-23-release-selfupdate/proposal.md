# 提案：三平台发行 + 自升级（release-selfupdate）

## Why

M1 底线清单第 12 条（立项报告 §三；ROADMAP M1）：「三平台发行 + 自升级」是最后一个
未交付条目。产品承诺是「单一原生可执行文件」（ADR-0001），发行面缺位等于这条底线不成立：
用户拿不到 macOS / Linux / Windows 三平台产物，也没有从旧版本升到新版本的通道。

## What Changes

1. **release.yml 三平台产物构建**：GitHub Actions 在打 tag（`v*`）时于三个原生 runner
   （macos-latest / ubuntu-latest / windows-latest）分别 `cargo build --release --locked -p dilu`，
   产物按 `dilu-<版本>-<平台三元组>` 命名，计算 SHA-256 校验和，一并上传到该 tag 的
   GitHub Release。agent 本体零改动。
2. **`dilu update` 自升级命令**：查询 GitHub Releases 最新 release，按当前平台三元组
   找到产物下载 URL，流式下载到临时文件，SHA-256 与 release 内校验和文件比对一致后
   原子替换当前可执行文件（写临时 → 保留旧文件为 `.bak` → rename）。下载走本仓已有的
   `ureq`（系统 TLS），不新增依赖；目标 URL 固定为 GitHub Releases 域名，凭据零需求。
3. **`dilu version` / `dilu --version`**：输出包版本（`harness_version()` 已有）。

## Capabilities

### New Capabilities

- `release-selfupdate`：三平台产物构建门 + `dilu update` 自升级 + 版本查询。

## Impact

- 新增 `.github/workflows/release.yml`（tag 触发，不接入 `make check` 门禁链——
  发行属 CI 产物构建，实装验证按冻结任务书标待确认）。
- `crates/dilu/src/main.rs` 增加两个子命令入口；自升级实现在新模块 `crates/dilu/src/selfupdate.rs`。
- `crates/dilu/Cargo.toml`：`ureq` 从 workspace 引入（已在 workspace 依赖里，无新第三方包）。
- 不改变任何既有行为契约；TUI 与工具面零变化。

## Non-goals（一个车道一个边界）

- **不做**真实发布、签名（codesign/notarization/Authenticode）、安装脚本（brew/scoop/winget
  formula）——这些需要 owner 持有的发行凭据，按冻结任务书标待确认；CI 产物构建照做。
- **不做**自动后台检查更新（无遥测立场；用户主动 `dilu update` 才联网）。
- **不做**降级/版本选择（`update` 只追最新 release；回滚靠替换前保留的 `.bak`）。
- **不做** Linux 之外的包管理器分发与自升级以外的更新通知 UI。
