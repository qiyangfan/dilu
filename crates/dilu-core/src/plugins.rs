use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;
use std::sync::Arc;

use crate::compression::SummaryExecutor;
use crate::tools::{Tool, WebSearchProvider};
use crate::{Provider, ToolDefinition};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PluginPermission {
    ReadWorkspace,
    WriteWorkspace,
    CommandExecution,
    NetworkAccess,
    ReadContextControl,
    UserInteraction,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
/// 插件描述符：id 全局唯一；permissions 是**声明性元数据**（ADR-0027）——
/// 供诊断展示与文档对账，不参与授权判定（授权唯一事实源在动作面
/// `Tool::action` → `ToolAction` × tier）。
pub struct PluginDescriptor {
    pub id: &'static str,
    pub permissions: &'static [PluginPermission],
}

pub enum PluginCapability<'a> {
    Tool(&'a dyn Tool),
    Provider(&'a dyn Provider),
    WebSearch(&'a dyn WebSearchProvider),
    SummaryExecutor(&'a dyn SummaryExecutor),
    /// 事件订阅者（收敛H，ADR-0016 决策 9 可见性半步）：trace/audit/hooks
    /// 以插件形态注册进 registry，plugin_manager list 可见；启停不开放
    /// （set_enabled 对本形态一律拒绝——审计不可停是安全红线，扩展只收紧）。
    Subscriber(&'a dyn crate::events::EventSubscriber),
}

pub trait NativePlugin: Send + Sync {
    fn descriptor(&self) -> PluginDescriptor;
    fn capability(&self) -> PluginCapability<'_>;
}

impl<T: NativePlugin + ?Sized> NativePlugin for Arc<T> {
    fn descriptor(&self) -> PluginDescriptor {
        self.as_ref().descriptor()
    }

    fn capability(&self) -> PluginCapability<'_> {
        self.as_ref().capability()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PluginRegistryError {
    EmptyId,
    DuplicateId(String),
    UnknownPlugin(String),
    /// 内部停用集合锁中毒：fail closed，当作注册表不可变故障上报。
    StatePoisoned,
    /// 订阅者（trace/audit/hooks）不接受停用（收敛H：审计不可停红线）。
    SubscriberNotDisableable(String),
    ToolDefinitionIdMismatch {
        plugin_id: String,
        tool_name: String,
    },
}

impl fmt::Display for PluginRegistryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyId => formatter.write_str("plugin identifier cannot be empty"),
            Self::DuplicateId(id) => {
                write!(formatter, "plugin identifier is already registered: {id}")
            }
            Self::UnknownPlugin(id) => {
                write!(formatter, "plugin is not registered: {id}")
            }
            Self::StatePoisoned => formatter.write_str("plugin registry state is unavailable"),
            Self::SubscriberNotDisableable(id) => write!(
                formatter,
                "event subscribers (trace/audit/hooks) cannot be disabled: {id}"
            ),
            Self::ToolDefinitionIdMismatch {
                plugin_id,
                tool_name,
            } => write!(
                formatter,
                "tool definition name does not match plugin identifier: {plugin_id} != {tool_name}"
            ),
        }
    }
}

impl Error for PluginRegistryError {}

#[derive(Default)]
pub struct PluginRegistry {
    plugins: BTreeMap<String, Box<dyn NativePlugin>>,
    /// 停用集合（热启停，ADR-0016 决策 7）：停用 = 遮蔽而非删，注册表保留定义。
    /// Arc 内部可变：AgentLoop 只持 &registry，热启停必须在共享引用上生效；
    /// Mutex 而非 RwLock 因查找路径短，争用风险低。
    disabled: std::sync::Arc<std::sync::Mutex<BTreeSet<String>>>,
}

/// 插件能力类别（plugin_manager 列表面向模型/用户的分类）。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    Tool,
    Provider,
    WebSearch,
    SummaryExecutor,
    Subscriber,
}

/// 单个插件的运行时状态（list_plugins 条目）。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct PluginStatus {
    pub id: String,
    pub kind: PluginKind,
    pub enabled: bool,
}

impl PluginRegistry {
    pub fn register(
        &mut self,
        plugin: impl NativePlugin + 'static,
    ) -> Result<(), PluginRegistryError> {
        let descriptor = plugin.descriptor();
        if descriptor.id.is_empty() {
            return Err(PluginRegistryError::EmptyId);
        }
        if let PluginCapability::Tool(tool) = plugin.capability() {
            let tool_name = tool.definition().name;
            if tool_name != descriptor.id {
                return Err(PluginRegistryError::ToolDefinitionIdMismatch {
                    plugin_id: descriptor.id.to_owned(),
                    tool_name,
                });
            }
        }
        if self.plugins.contains_key(descriptor.id) {
            return Err(PluginRegistryError::DuplicateId(descriptor.id.to_owned()));
        }

        self.plugins
            .insert(descriptor.id.to_owned(), Box::new(plugin));
        Ok(())
    }

    pub fn descriptor(&self, id: &str) -> Option<PluginDescriptor> {
        self.plugins.get(id).map(|plugin| plugin.descriptor())
    }

    /// 热启停（ADR-0016 决策 7）：false = 遮蔽（定义不可见、能力不可取），
    /// true = 恢复；注册表条目永不删除，授权缓存失效由调用方（宿主）负责。
    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<(), PluginRegistryError> {
        if !self.plugins.contains_key(id) {
            return Err(PluginRegistryError::UnknownPlugin(id.to_owned()));
        }
        // 订阅者不开放热启停（收敛H）：审计不可停是安全红线（宪法 Article 2
        // ——能改项目文件的人不能顺手续掉审计），trace/hooks 同口径收紧；
        // 可见面只在 list_plugins（ADR-0016 决策 9）。
        if let Some(plugin) = self.plugins.get(id)
            && matches!(plugin.capability(), PluginCapability::Subscriber(_))
            && !enabled
        {
            return Err(PluginRegistryError::SubscriberNotDisableable(id.to_owned()));
        }
        let mut disabled = self
            .disabled
            .lock()
            .map_err(|_| PluginRegistryError::StatePoisoned)?;
        if enabled {
            disabled.remove(id);
        } else {
            disabled.insert(id.to_owned());
        }
        Ok(())
    }

    fn is_enabled(&self, id: &str) -> bool {
        self.disabled
            .lock()
            .map(|disabled| !disabled.contains(id))
            .unwrap_or(false)
    }

    /// 全部插件运行时状态（含停用项），按 ID 字典序。
    pub fn list_plugins(&self) -> Vec<PluginStatus> {
        self.plugins
            .iter()
            .map(|(id, plugin)| {
                let kind = match plugin.capability() {
                    PluginCapability::Tool(_) => PluginKind::Tool,
                    PluginCapability::Provider(_) => PluginKind::Provider,
                    PluginCapability::WebSearch(_) => PluginKind::WebSearch,
                    PluginCapability::SummaryExecutor(_) => PluginKind::SummaryExecutor,
                    PluginCapability::Subscriber(_) => PluginKind::Subscriber,
                };
                PluginStatus {
                    id: id.clone(),
                    kind,
                    enabled: self.is_enabled(id),
                }
            })
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<PluginCapability<'_>> {
        if !self.is_enabled(id) {
            return None;
        }
        self.plugins.get(id).map(|plugin| plugin.capability())
    }

    pub fn tool(&self, id: &str) -> Option<&dyn Tool> {
        match self.get(id) {
            Some(PluginCapability::Tool(tool)) => Some(tool),
            _ => None,
        }
    }

    pub fn provider(&self, id: &str) -> Option<&dyn Provider> {
        match self.get(id) {
            Some(PluginCapability::Provider(provider)) => Some(provider),
            _ => None,
        }
    }

    pub fn web_search_provider(&self, id: &str) -> Option<&dyn WebSearchProvider> {
        match self.get(id) {
            Some(PluginCapability::WebSearch(provider)) => Some(provider),
            _ => None,
        }
    }

    pub fn summary_executor(&self, id: &str) -> Option<&dyn SummaryExecutor> {
        match self.get(id) {
            Some(PluginCapability::SummaryExecutor(executor)) => Some(executor),
            _ => None,
        }
    }

    /// 注册表里唯一的首个摘要插件；ID 未约定，调用方按注册顺序取第一个。
    /// SummaryFallback 需要 'static 句柄，克隆能力由执行器自己的
    /// `shared_handle` 提供（trait 要求项，可经 vtable 调用）。
    pub fn first_summary_executor(&self) -> Option<Arc<dyn SummaryExecutor>> {
        self.plugins
            .iter()
            .filter(|(id, _)| self.is_enabled(id))
            .find_map(|(_, plugin)| match plugin.capability() {
                PluginCapability::SummaryExecutor(executor) => Some(executor.shared_handle()),
                _ => None,
            })
    }

    pub fn tool_definitions(&self) -> Vec<ToolDefinition> {
        self.plugins
            .iter()
            .filter(|(id, _)| self.is_enabled(id))
            .filter_map(|(_, plugin)| match plugin.capability() {
                PluginCapability::Tool(tool) => Some(tool.definition()),
                PluginCapability::Provider(_)
                | PluginCapability::WebSearch(_)
                | PluginCapability::SummaryExecutor(_)
                | PluginCapability::Subscriber(_) => None,
            })
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.plugins.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use crate::ToolDefinition;
    use crate::plugins::{
        NativePlugin, PluginCapability, PluginDescriptor, PluginKind, PluginPermission,
        PluginRegistry, PluginRegistryError,
    };
    use crate::tools::{
        BashTool, EditFileTool, ReadFileTool, SearchFilesTool, Tool, ToolContext, ToolError,
        WebSearchTool, WriteFileTool,
    };

    struct FixtureTool {
        id: &'static str,
        description: &'static str,
    }

    impl NativePlugin for FixtureTool {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: self.id,
                permissions: &[PluginPermission::ReadWorkspace],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Tool(self)
        }
    }

    impl Tool for FixtureTool {
        fn name(&self) -> &'static str {
            self.id
        }

        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: self.id.to_owned(),
                description: self.description.to_owned(),
                input_schema: json!({"type": "object"}),
            }
        }

        fn execute(&self, _: &Value, _: &ToolContext) -> Result<Value, ToolError> {
            Ok(Value::Null)
        }
    }

    fn tool(id: &'static str, description: &'static str) -> FixtureTool {
        FixtureTool { id, description }
    }

    #[test]
    fn rejects_empty_plugin_ids_without_changing_registry() {
        let mut registry = PluginRegistry::default();

        let result = registry.register(tool("", "empty"));

        assert_eq!(result, Err(PluginRegistryError::EmptyId));
        assert!(registry.is_empty());
    }

    #[test]
    fn duplicate_plugin_ids_leave_the_existing_plugin_available() -> Result<(), PluginRegistryError>
    {
        let mut registry = PluginRegistry::default();
        registry.register(tool("read_file", "original"))?;

        let result = registry.register(tool("read_file", "replacement"));

        assert_eq!(
            result,
            Err(PluginRegistryError::DuplicateId("read_file".to_owned()))
        );
        let definition = registry
            .tool_definitions()
            .into_iter()
            .next()
            .ok_or(PluginRegistryError::EmptyId)?;
        assert_eq!(definition.description, "original");
        Ok(())
    }

    #[test]
    fn built_in_tools_publish_nonempty_model_definitions_and_permissions()
    -> Result<(), PluginRegistryError> {
        let mut registry = PluginRegistry::default();
        registry.register(BashTool::new("/bin/bash", Vec::new()))?;
        registry.register(EditFileTool)?;
        registry.register(ReadFileTool)?;
        registry.register(SearchFilesTool)?;
        registry.register(WebSearchTool::new(None))?;
        registry.register(WriteFileTool)?;

        let definitions = registry.tool_definitions();

        assert_eq!(
            definitions
                .iter()
                .map(|definition| definition.name.as_str())
                .collect::<Vec<_>>(),
            [
                "bash",
                "edit_file",
                "read_file",
                "search_files",
                "web_search",
                "write_file"
            ]
        );
        assert!(definitions.iter().all(|definition| {
            !definition.description.is_empty()
                && definition
                    .input_schema
                    .get("required")
                    .is_some_and(Value::is_array)
        }));
        assert_eq!(
            registry
                .descriptor("bash")
                .map(|descriptor| descriptor.permissions),
            Some(&[PluginPermission::CommandExecution][..])
        );
        assert_eq!(
            registry
                .descriptor("web_search")
                .map(|descriptor| descriptor.permissions),
            Some(&[PluginPermission::NetworkAccess][..])
        );
        Ok(())
    }

    #[test]
    fn registered_tool_definitions_are_ordered_and_include_declared_permissions()
    -> Result<(), PluginRegistryError> {
        let mut registry = PluginRegistry::default();
        registry.register(tool("z_tool", "last"))?;
        registry.register(tool("a_tool", "first"))?;

        let definitions = registry.tool_definitions();

        assert_eq!(
            definitions
                .iter()
                .map(|definition| definition.name.as_str())
                .collect::<Vec<_>>(),
            ["a_tool", "z_tool"]
        );
        let descriptor = registry
            .descriptor("a_tool")
            .ok_or(PluginRegistryError::EmptyId)?;
        assert_eq!(descriptor.permissions, [PluginPermission::ReadWorkspace]);
        Ok(())
    }

    #[test]
    fn disable_shadows_tool_without_deleting_registration() -> Result<(), PluginRegistryError> {
        let mut registry = PluginRegistry::default();
        registry.register(tool("probe_tool", "shadow me"))?;

        registry.set_enabled("probe_tool", false)?;

        // 遮蔽而非删（ADR-0016 决策 7）：定义不可见、不可执行，但注册表保留。
        assert!(registry.tool("probe_tool").is_none());
        assert!(registry.tool_definitions().is_empty());
        assert!(registry.descriptor("probe_tool").is_some());
        let status = registry
            .list_plugins()
            .into_iter()
            .find(|plugin| plugin.id == "probe_tool")
            .ok_or(PluginRegistryError::EmptyId)?;
        assert!(!status.enabled);
        assert_eq!(status.kind, PluginKind::Tool);

        // 重新启用即恢复：热启停不重建注册表。
        registry.set_enabled("probe_tool", true)?;
        assert!(registry.tool("probe_tool").is_some());
        assert_eq!(registry.tool_definitions().len(), 1);
        Ok(())
    }

    #[test]
    fn disable_unknown_plugin_is_an_error() {
        let registry = PluginRegistry::default();
        assert_eq!(
            registry.set_enabled("ghost", false),
            Err(PluginRegistryError::UnknownPlugin("ghost".to_owned()))
        );
    }
}

#[cfg(test)]
mod subscriber_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use crate::audit::AuditSubscriber;
    use crate::events::{EventKind, EventSubscriber, LifecycleEvent};
    use crate::plugins::{
        NativePlugin, PluginCapability, PluginKind, PluginRegistry, PluginRegistryError,
    };

    /// 收敛H 可见性半步：audit 订阅者以 Subscriber 形态在 list_plugins 可见，
    /// set_enabled 禁用被类型化拒绝（审计不可停红线），注册表条目不受影响。
    #[test]
    fn audit_subscriber_is_visible_and_not_disableable() -> Result<(), Box<dyn std::error::Error>> {
        struct NullSubscriber;
        impl EventSubscriber for NullSubscriber {
            fn on_event(&self, _: &LifecycleEvent) {}
        }

        let mut registry = PluginRegistry::default();
        let audit_dir =
            std::env::temp_dir().join(format!("dilu-plugin-audit-vis-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&audit_dir);
        let audit_path = audit_dir.join("audit.jsonl");
        registry.register(
            AuditSubscriber::open(&audit_path).map_err(|_| PluginRegistryError::StatePoisoned)?,
        )?;
        let _ = std::fs::remove_file(audit_path);
        // 上面用真实 audit 文件过重——直接注册空订阅者验证形态即可，
        // audit 的 NativePlugin 形态由独立断言覆盖。
        let _ = NullSubscriber;

        let statuses = registry.list_plugins();
        let audit = statuses
            .iter()
            .find(|status| status.id == "audit")
            .ok_or(PluginRegistryError::EmptyId)?;
        assert_eq!(audit.kind, PluginKind::Subscriber);
        assert!(audit.enabled);

        let error = registry
            .set_enabled("audit", false)
            .expect_err("subscriber disable must be rejected");
        assert!(
            error.to_string().contains("cannot be disabled"),
            "typed rejection expected: {error}"
        );
        // 仍可见且启用：遮蔽不生效。
        let statuses = registry.list_plugins();
        let audit = statuses
            .iter()
            .find(|status| status.id == "audit")
            .ok_or(PluginRegistryError::EmptyId)?;
        assert!(audit.enabled);
        Ok(())
    }

    /// audit 订阅者的 NativePlugin 形态锚点（收敛H）：descriptor/capability。
    #[test]
    fn audit_subscriber_publishes_subscriber_capability() {
        let dir =
            std::env::temp_dir().join(format!("dilu-plugin-audit-cap-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let subscriber = AuditSubscriber::open(&dir.join("audit.jsonl")).expect("audit opens");
        assert_eq!(subscriber.descriptor().id, "audit");
        assert!(matches!(
            subscriber.capability(),
            PluginCapability::Subscriber(_)
        ));
        let _ = std::fs::remove_dir_all(dir);
        let _ = EventKind::SessionStart;
    }
}
