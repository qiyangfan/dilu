# 任务：密钥路径默认减法

- [x] 1. 红（安全/权限域测试先行）：`read_file_rejects_env_file`、
  `search_skips_credential_files`、`hook_process_strips_sensitive_env` 三测试
  先红（记录 red-record.md）；判定函数 `is_credential_like_path` 名单实现
- [x] 2. read 缝落地：read_file 在 open 前拦截凭据形态路径（类型化错误 +
  英文 message）；edit_file 经同缝自动受保护；三测试转绿
- [x] 3. search 缝落地：search_file 在读字节前跳过凭据形态文件（continue 遍历，
  不报错）；`search_skips_credential_files` 转绿
- [x] 4. hooks 环境减法：SHELL_ENV_ALLOWLIST 单源挪 dilu-core（tools.rs pub const），
  dilu config.rs 引用；run_hook_process env_clear + 白名单注入；
  `hook_process_strips_sensitive_env` 转绿
- [x] 5. MCP / bash 减法回归钉子：新增 `mcp_server_env_strips_sensitive_variables`
  （真 echo 服务器回显环境，测试先 unsafe set_var 注入 FAKE_SECRET/FAKE_TOKEN/
  DILU_FAKE_API_KEY 三个变量再连接，断言被逐摘除输出 clean——评审 P1-1
  修复后为真注入非平凡通过）；bash 减法由既有
  `runs_authorized_command_in_workspace_with_clean_environment` 钉住
  （OPENAI_API_KEY/service_secret/MCP_ACCESS_TOKEN 三形全部 unset）
- [x] 6. 独立评审（fresh reviewer）：对照 delta Requirement 逐条核对；
  宪法 Article 3 密钥红线复查。结论 BLOCK→两 P1 已修：①MCP 测试补真注入；
  ②凭据拒读补 `emit_credential_denial`（source=credential_policy 落 denied，
  新测试 credential_denial_emits_denied_decision_with_policy_source 钉住，
  spec 同步补 AND 子句）；P2 两条记入 design D3b 台账
- [ ] 7. 归档 + ROADMAP 勒稽回写 + 闭环提交（make check 全绿后）
- [ ] 7. 修复评审问题；strict 校验 OpenSpec、归档本 change、ROADMAP M2
  密钥减法条目勾稽回写
