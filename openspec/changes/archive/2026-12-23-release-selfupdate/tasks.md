# Tasks: release-selfupdate

- [x] 1.1 红起点（测试先行）：selfupdate 模块纯逻辑测试——资产名组装（平台三元组）、
      URL 域锁定校验（非 GitHub Releases 域拒绝）、校验和文本解析与比对（含大小写、
      缺失行、多列格式）先红
- [x] 1.2 selfupdate 实现：ureq 下载（限读上限）+ SHA-256 校验 + 原子替换（.bak 保留）
      + 平台不匹配/限流/网络失败的英文报错；全部错误类型显式，无 unwrap/expect
- [x] 2.1 CLI 接线：`dilu update` 与 `dilu version` / `dilu --version` 子命令；
      version 不启 TUI；update 失败退出码非零
- [x] 2.2 绿验证：模块单测 + workspace 全测试过；clippy/fmt 绿；负向验收——
      校验和不匹配拒绝替换红一次实录（本地伪造 release 结构，tampered payload 拒绝替换、
      现有二进制字节不变）
      （红记录：测试先行写 selfupdate 测试时编译红 E0599 no method `iter` on Sha256
      （漏 finalize）+ main 无 update_command；绿记录：dilu 80 passed（8 个 selfupdate 新测试）、
      clippy -D warnings、fmt 绿；`dilu --version`/`version` 输出 dilu 0.0.0；
      `dilu update` 对不存在仓库 fail closed 退出码 1（LookupFailed，英文文案）；
      release 构建本机 macOS aarch64 通过（11.9MB 单二进制））
- [x] 3.1 release.yml：v* tag 触发，三原生 runner `cargo build --release --locked`，
      产物 + SHA-256 校验和上传 GitHub Release；actionlint 过（进 make ci-lint 面）
- [x] 3.2 独立评审（reviewer 子代理，只读）：确认域锁定/限读/fail closed/命名一致/
      非 200 走 DownloadFailed（ureq 默认 Status 错误）/凭据零需求九项正确；
      Findings：P1 F1 执行位丢失、P2 F2 回滚静默吞、P3 F3 空行致整体失败、
      F4 spec 措辞偏离、F5 恒真断言、F6 120s 慢网临界
- [x] 3.3 评审返工（如有）+ 复验；归档本 change；ROADMAP M1「三平台发行 + 自升级」勾稽回写
      （返工实录：F1 修——unix 下继承现有二进制权限后再 rename，补
      successful_update_preserves_executable_bit 断言 mode&0o111≠0；F2 修——回滚失败时
      错误文案附 .bak 路径；F3 修——坏行 continue 跳过，补空行/残行测试；F4 修——
      spec 补一句 checksum URL 可由 tag+常量构造；F5 修——删恒真 `|| true`；
      F6 记须知项不改码。复验：dilu 82 passed（10 个 selfupdate 测试）、
      workspace clippy -D warnings 零 error、fmt 绿、actionlint 绿、strict 校验过）
      （实装验证与真实发布按冻结任务书标待确认：CI 产物构建已交付，签名/公证、
      安装渠道、真实 release 动作须 owner 凭据与逐次授权）

## 待确认项登记

- 真实发布与三平台实装运行验证：需要 owner 的 GitHub 仓库与逐次发布授权；已排除：
  本机已做 macOS aarch64 release 构建验证与 Linux/Windows 交叉编译体检（交叉编译
  因 rquickjs C 代码需要目标平台 C 编译器失败，属本机环境限制，CI 原生 runner 不受影响）。
- 签名与公证凭据（Apple Developer ID / Windows 签名证书）：缺失，标待确认。
