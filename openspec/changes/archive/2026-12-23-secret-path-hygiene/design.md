# 设计：密钥路径默认减法

## D1 凭据文件拒读：名单 + 路径形态判定，落在读取函数内

判定函数 `is_credential_like_path(path: &Path) -> bool`（file.rs 内 pub(crate)，
search.rs 复用）：

- 取路径全组件拼接文本（workspace 相对路径），按文件名末段匹配：
  精确名 `.env`、`.netrc`、`id_rsa`、`id_ed25519`、`credentials`（且父段为
  `.aws`）；前缀 `.env.`；后缀 `.pem`、`.key`；前缀 `id_rsa.`、`id_ed25519.`。
- 大小写不敏感（Windows 文件系统不区分大小写，macOS 默认也不区分）。
- 纯路径判定，不触文件系统、不做内容嗅探（fail closed：宁可错杀，不做
  「读了再看」——读了就已泄露）。

落点：`read_file()` 内在 `workspace.open(path)` 之前拦截；`search_file()`
在 `open(name)` 之前拦截（跳过该文件，continue 遍历，不报错）。edit_file
经 read_file 同缝受保护；write 不拦（Non-goals）。

被否决备选：在审批层（permissions.rs access_class）拦——否决，因为授权
判定应保持「档位 × 动作类型」二维正交，文件名名单是内容安全策略，混入
授权层会让权限矩阵带文件名知识；且 search 遍历不逐文件过审批层，还得
再抄一份名单，两处口径会漂。

## D2 hooks 环境减法：复用 bash 白名单

`run_hook_process` 加 `.env_clear()` + 逐个 `.env()` 注入白名单（同
config.rs `approved_shell_environment` 的 ALLOWED 单）。白名单单源问题：
ALLOWED 在 dilu（config.rs），hooks 在 dilu-core——把单挪到 dilu-core
tools.rs `pub const SHELL_ENV_ALLOWLIST`，dilu config.rs 引用之（依赖方向
dilu → dilu-core 已成立）。

hook 需要的输入走 stdin JSON payload（已有），不靠环境传参——白名单
收紧不损功能。被否决备选：给 hooks 单独更宽名单——否决，第三方 hook
是最不可信执行面，名单只减不增（宪法 Article 6 同构）。

## D3 清单维护与告警

名单硬编码在 `is_credential_like_path`，注释指明扩展须走新 change
（默认减法只增不减）。拒读错误 message 英文（对外口径）：
`credential-like file is not readable: <name>`。审计：授权层 `emit_decision`
在操作前按档位发射（凭据拦截发生在授权之后的 operation 内，授权层记
allowed），因此凭据拒读由 `emit_credential_denial` 以 source=`credential_policy`
补发一条 denied——审计叙事与实际结果一致（宪法 Article 8）。搜索跳过属
工具内行为不产生授权事件（无决策，只有读取行为本身被跳过）。

## D3b 评审修复与台账（2026-12-23，fresh reviewer 后）

- P1-1：MCP 回归钉子测试原先未注入 FAKE 变量（平凡通过）；已补
  `std::env::set_var` 真注入（edition 2024 unsafe，单线程测试进程安全）。
- P2 台账（report-only，名单扩展须走新 change，只增不减）：
  `id_ecdsa`/`id_dsa`/`id_ed25519_sk`（FIDO 无点号）、`*.p12`/`*.pfx`、
  `.git-credentials` 不在名单；symbol.rs:282 符号工具直读任意 workspace
  文件不经名单。均记后续增强候选。

## D4 测试先行（权限/安全域，先红后绿）

红：`read_file_rejects_env_file`（.env 在 workspace 内，断言类型错误且
文件未读）、`search_skips_credential_files`（.env + server.pem + id_rsa
不出现也不影响普通文件命中）、`hook_process_strips_sensitive_env`（unix：
hook 命令用 `/usr/bin/env` 回显，断言注入的 FAKE_API_KEY 不出现、PATH
在）。红记录落 red-record.md。
