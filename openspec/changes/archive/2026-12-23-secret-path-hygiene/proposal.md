# 提案：密钥路径默认减法（secret-path-hygiene）

## 为什么

ROADMAP M2「密钥路径默认减法：环境变量减法 + 凭据文件默认拒读」。现状两处缺口：

1. **凭据文件可读**：`read_file` / `search_files` 对 workspace 内 `.env`、
   `*.pem`、`id_rsa` 等凭据文件无差别放行——模型一句「看看 .env」即可把密钥
   读进上下文，再经任何外发面泄露。
2. **hooks 环境全量继承**：hook 子进程（hooks.rs `run_hook_process`）未做
   环境减法，bash 工具（`env_clear` + 白名单）与 MCP 客户端（逐摘除
   KEY/SECRET/TOKEN）都已做，hooks 是唯一漏网——第三方 hook 脚本可静默
   读走全量环境变量。

宪法 Article 3：密钥永不托管；KEY/SECRET/TOKEN 环境变量默认不透传。
本 change 把「默认减法」补齐到最后的两个读取面。

## 变更内容

1. **凭据文件默认拒读**（dilu-core）：read_file / search_files 对 workspace
   内凭据形态文件路径默认拒绝（类型化错误，不读内容、不返回摘要）：
   - 名单：`.env`、`.env.*`、`*.pem`、`*.key`、`id_rsa`、`id_rsa.*`、
     `id_ed25519`、`id_ed25519.*`、`.netrc`、`.aws/credentials`；
   - search_files 遍历跳过上述文件（不读字节、不返回路径与摘要）；
   - 拒读是路径形态判定（fail closed）：不尝试读内容再判断，不做内容嗅探。
2. **hooks 环境减法**（dilu-core）：hook 子进程环境 = `env_clear` + 白名单
   （PATH/HOME/TMPDIR/TEMP/TMP/LANG/LC_ALL/SYSTEMROOT，与 bash 工具
   `approved_shell_environment` 同单；不透传 KEY/SECRET/TOKEN，宪法 Article 3）。
3. **MCP / bash 现状收口确认**（不加代码）：两处已有减法以测试钉住回归
   （已存在则只补缺口断言）。

## Non-goals

- 不做凭据文件读放行开关（默认减法无 opt-out；个别文件确需读取时用户可在
  授权对话里自行处理，不提供配置逃生门——与审计流同口径）。
- 不做内容嗅探 / 密钥模式扫描（形态判定足够拦住误读；扫描误报率高且属
  事后拦截，非「默认减法」口径）。
- 不改 provider 凭据注入路径（ANTHROPIC_API_KEY 等进请求头属
  model-providers spec 既有契约，不受影响）。
- 不覆盖凭据文件写入面（write_file 本就限定 workspace 且编辑走锚点；
  凭据文件通常不在 workspace 内，写面不加额外名单——记为后续增强）。

## 验收口径

- 无凭据文件时所有既有测试零变化（名单不误伤普通文件）。
- 拒读路径返回类型化错误且审计流可见 denied 决策（source=`credential_policy` 补记，与既有拒绝同形态）。
- hook 子进程环境无 KEY/SECRET/TOKEN（cfg(unix) 测试直接断言 /proc 自环境
  或回显脚本）。

## 受影响 ADR

- ADR-0005（安全底座）：读取面收敛属安全 P0 延伸。
- ADR-0016（工具系统）：工具默认行为变更走本 change 归档。
- 宪法 Article 3（密钥红线）为本 change 上位依据。
