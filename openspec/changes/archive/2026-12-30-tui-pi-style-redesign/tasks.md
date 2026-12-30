# Tasks

## 1. 界面重做

- [x] 1.1 去掉持久顶栏与角色前缀，用户消息改为整行底色，助手正文保持终端默认色。（`crates/dilu/src/tui.rs`；TUI 测试 77 项通过。）
- [x] 1.2 输入区改为细线加单行输入，状态栏持续显示模型、用量、目录与分支，并按宽度收起次要信息。（`persistent_status_bar_shows_model_usage_workspace_and_branch`、`narrow_footer_keeps_action_hints_and_drops_usage_summary` 通过。）
- [x] 1.3 空状态展示品牌标识与只列实际加载资源的摘要。（`empty_state_lists_only_loaded_resources` 通过。）

## 2. 双语与正确性

- [x] 2.1 支持中英双语、`DILU_LANG` 覆盖与 `/lang` 实时切换。（`locale_resolution_and_language_commands_cover_system_override_and_aliases`、`lang_command_switches_copy_without_dispatching_and_preserves_normal_messages` 通过。）
- [x] 2.2 启动资源摘要与真实加载同源，修复子目录分支、预换行滚动与技能名解析问题。（新增 6 个回归测试通过。）

## 3. 验证

- [x] 3.1 `make check` 全绿，覆盖格式、clippy、workspace 测试、依赖检查、密钥扫描、文档检查、OpenSpec strict 与 actionlint。
