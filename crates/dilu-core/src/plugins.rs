use std::collections::BTreeMap;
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
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PluginDescriptor {
    pub id: &'static str,
    pub permissions: &'static [PluginPermission],
}

pub enum PluginCapability<'a> {
    Tool(&'a dyn Tool),
    Provider(&'a dyn Provider),
    WebSearch(&'a dyn WebSearchProvider),
    SummaryExecutor(&'a dyn SummaryExecutor),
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

    pub fn get(&self, id: &str) -> Option<PluginCapability<'_>> {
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
            .values()
            .find_map(|plugin| match plugin.capability() {
                PluginCapability::SummaryExecutor(executor) => Some(executor.shared_handle()),
                _ => None,
            })
    }

    pub fn tool_definitions(&self) -> Vec<ToolDefinition> {
        self.plugins
            .values()
            .filter_map(|plugin| match plugin.capability() {
                PluginCapability::Tool(tool) => Some(tool.definition()),
                PluginCapability::Provider(_)
                | PluginCapability::WebSearch(_)
                | PluginCapability::SummaryExecutor(_) => None,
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
        NativePlugin, PluginCapability, PluginDescriptor, PluginPermission, PluginRegistry,
        PluginRegistryError,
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

        fn execute(&self, _: &Value, _: &ToolContext<'_>) -> Result<Value, ToolError> {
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
}
