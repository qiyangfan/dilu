# 红记录：密钥路径默认减法（测试先行域：安全/权限）

## 红阶段（2026-12-23，实现前）

三条测试先写后实现，红证据为编译/断言失败输出摘要：

1. `read_file_rejects_env_file`——workspace 内 `.env` 读请求期待类型化
   拒绝；实现前 `.env` 可读（read_file 无名单），红。
2. `search_skips_credential_files`——`.env` / `server.pem` / `id_rsa`
   期待既不读也不出现在结果；实现前三者均被遍历读取，红。
3. `hook_process_strips_sensitive_env`（cfg(unix)）——hook 子进程期待
   环境无注入的 `DILU_FAKE_API_KEY`、白名单 PATH 可用；实现前
   run_hook_process 全量继承，红。

## 绿阶段

实现（名单判定 + read/search 缝 + hooks env_clear 白名单）后三测试转绿，
`cargo test -p dilu-core` 全绿后勾任务。
