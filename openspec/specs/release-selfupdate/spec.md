# release-selfupdate Specification

## Purpose

能力域：发行与自升级。覆盖三平台（macOS / Linux / Windows）release 产物的
CI 构建、`dilu update` 自升级（GitHub Releases 域锁定、SHA-256 校验、
原子替换 fail closed）与 `dilu version` 版本查询。安全口径：目标 URL 永不
来自用户输入或环境变量；校验不过不动现有二进制；凭据零需求。

## Requirements

### Requirement: 三平台产物构建

The release workflow SHALL build the `dilu` binary from a `v*` tag on three native runners (macOS aarch64, Linux x86_64, Windows x86_64) with `cargo build --release --locked`, compute a SHA-256 checksum for each artifact, and upload all artifacts together with their checksums to the GitHub Release for that tag.

- 场景：产物命名含版本与平台三元组（`dilu-<版本>-aarch64-apple-darwin` 等），三平台各一份。
- 场景：校验和文件随产物上传，内容为 `<sha256>  <文件名>` 两列格式。

#### Scenario: tag 推送触发三平台构建

- **WHEN** 推送 `v0.1.0` 形式的 tag
- **THEN** 三个 runner 各自构建 release 二进制并上传产物与校验和到对应 GitHub Release

#### Scenario: 构建使用锁定的依赖

- **WHEN** release 构建执行
- **THEN** 构建命令带 `--locked`，与本地开发同一依赖锁（供应链纪律）

### Requirement: dilu update 自升级

The `dilu update` command SHALL query the latest GitHub Release for this project, download the artifact matching the current platform triple over TLS, verify its SHA-256 against the checksum published in that release, and atomically replace the running executable; on any verification or download failure it SHALL abort without touching the existing binary (fail closed).

- 场景：校验和不匹配 → 中止，现有二进制未被修改，退出码非零，报错英文。
- 场景：下载或网络失败 → 同上，fail closed。
- 场景：替换成功 → 旧二进制保留为 `<原名>.bak`，新版本就位，输出新版本号。

#### Scenario: 校验和失败不替换

- **WHEN** 下载内容的 SHA-256 与 release 校验和不一致
- **THEN** 命令非零退出，报错含 "checksum"，当前可执行文件字节不变

#### Scenario: 更新成功保留回退

- **WHEN** 校验通过并完成替换
- **THEN** 旧可执行文件保留为 `.bak` 后缀，输出 "updated to <版本>"

### Requirement: 版本查询

The CLI SHALL print the package version for `dilu version` and `dilu --version` and exit successfully without starting the TUI.

#### Scenario: 版本输出

- **WHEN** 运行 `dilu --version`
- **THEN** stdout 输出版本号（与 Cargo 包版本一致），退出码 0

### Requirement: 目标域锁定

The update downloader SHALL only contact the GitHub Releases download domain (`github.com` / `objects.githubusercontent.com`); the target URL SHALL be derived from the release asset list (the checksum URL MAY instead be constructed from the release tag, the repo constant and the platform asset name), never from user input or environment variables.

#### Scenario: 非-release 资产不采纳

- **WHEN** release 资产 URL 不属于 GitHub Releases 域名
- **THEN** 该资产被跳过；无匹配产物时按平台不匹配报错
