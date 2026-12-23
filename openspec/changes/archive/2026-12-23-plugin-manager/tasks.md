- [x] 1.1 红起点（测试先行）：plugins.rs 停用遮蔽测试（disable_shadows_tool_without_deleting_registration、
      disable_unknown_plugin_is_an_error）先红（set_enabled/list_plugins/PluginKind 不存在）
- [x] 1.2 注册表实现：disabled 集合（Arc<Mutex<BTreeSet>>）+ set_enabled(&self) + list_plugins +
      读取路径遮蔽（get/tool/provider/web_search_provider/summary_executor/tool_definitions/first_summary_executor）
- [x] 1.3 红起点（测试先行）：agent.rs plugin_manager 三测试先红（Tool is not registered）
- [x] 2.1 AgentLoop 实现：ToolAction::ManagePlugins（执行类）+ execute_plugin_manager_tool
      （list/enable/disable）+ visible_tool_definitions 注入定义（目录模式保留）
- [x] 2.2 绿验证：workspace 全测试过；负向验收——只读档拒绝一次实录
- [x] 3.1 独立评审（reviewer 子代理，只读）
      （2026-12-23 评审 MERGE：七项核验全过——遮蔽语义/授权面/锁中毒 fail closed/红绿勾稽/
      定义注入/宪法红线/tasks 勾稽；P2 错误文案手拼 JSON 未转义已修（改 json! 宏），
      P3 过期注释已修；复验 workspace 295 passed / clippy / fmt 全绿）
- [x] 3.2 评审返工（P2/P3 已修）+ 复验绿；归档本 change；ROADMAP M1「plugin_manager 基础」勾稽回写
