//! MCP 工具桥：把一个 MCP 服务器的工具投影成 dilu 原生 `Tool`。
//!
//! 命名空间 `mcp.<server>.<tool>`；审批走 `ToolAction::McpCall`（执行类，
//! mcp-client D0）；连接失败投影为类型化 `ToolError`，错误文本不带连接参数
//! （`McpError` Display 已保证）。`is_error=true` 的结果映射为 `Ok(json)`
//! 带错误标记，不抛错（spec：结果原样投影）。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::Value;

use dilu_core::ToolDefinition;
use dilu_core::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use dilu_core::tools::{Tool, ToolAction, ToolContext, ToolError, ToolErrorKind};

use crate::{McpConnection, McpError, McpErrorKind, McpServerConfig};

const MAX_INTERNED_TOOL_IDS: usize = 4096;
const MAX_TOOL_ID_BYTES: usize = 512;
static TOOL_IDS: OnceLock<Mutex<HashMap<String, &'static str>>> = OnceLock::new();

#[derive(Debug, Clone)]
/// 一个 MCP 服务器工具的原生投影；同一服务器的多个桥共享一条连接。
pub struct McpBridge {
    connection: Arc<McpConnection>,
    descriptor: PluginDescriptor,
    /// `Tool::name` 与 `PluginDescriptor::id` 要求静态字符串，因此工具 id
    /// 由进程内有上限的 interner 持有；同名桥复用同一份字符串。
    definition: ToolDefinition,
    server: String,
    tool: String,
}

impl McpBridge {
    /// 连接一个 MCP 服务器并为其工具生成桥；服务器名含 `.` 时返回类型化错误
    /// （会破坏 `mcp.<server>.<tool>` 两段解析），不 panic。个别工具名含 '.' 时
    /// 跳过该工具继续，不作为服务器级失败。
    pub fn for_server(config: &McpServerConfig) -> Result<Vec<Self>, ToolError> {
        Ok(McpServerConnection::connect(config)?.bridges)
    }
}

/// 一个活动服务器及其工具桥。即使服务器没有工具，此句柄也保留子进程连接。
#[derive(Debug, Clone)]
pub struct McpServerConnection {
    server: String,
    _connection: Arc<McpConnection>,
    bridges: Vec<McpBridge>,
}

impl McpServerConnection {
    pub fn connect(config: &McpServerConfig) -> Result<Self, ToolError> {
        if config.name.contains('.') {
            return Err(ToolError::new(ToolErrorKind::InvalidInput));
        }
        let connection = crate::connect(config).map_err(project_error)?;
        let tools = connection.list_tools().map_err(project_error)?;
        let connection = Arc::new(connection);
        let mut bridges = Vec::with_capacity(tools.len());
        for tool in tools {
            // 单个工具名含 '.' 只跳过该工具，不拖垮整台服务器（评审 P2-1）。
            if tool.name.contains('.') {
                continue;
            }
            let id = intern_tool_id(&config.name, &tool.name)?;
            bridges.push(McpBridge {
                connection: Arc::clone(&connection),
                descriptor: PluginDescriptor {
                    id,
                    permissions: &[PluginPermission::CommandExecution],
                },
                definition: ToolDefinition {
                    name: id.to_owned(),
                    description: tool.description.unwrap_or_default(),
                    input_schema: tool.input_schema,
                },
                server: config.name.clone(),
                tool: tool.name,
            });
        }
        Ok(Self {
            server: config.name.clone(),
            _connection: connection,
            bridges,
        })
    }

    pub fn server_name(&self) -> &str {
        &self.server
    }

    pub fn bridges(&self) -> &[McpBridge] {
        &self.bridges
    }
}

fn intern_tool_id(server: &str, tool: &str) -> Result<&'static str, ToolError> {
    let id = format!("{}{}.{}", crate::MCP_TOOL_PREFIX, server, tool);
    if id.len() > MAX_TOOL_ID_BYTES {
        return Err(ToolError::new(ToolErrorKind::McpUnavailable));
    }
    let ids = TOOL_IDS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut ids = ids
        .lock()
        .map_err(|_| ToolError::new(ToolErrorKind::McpUnavailable))?;
    if let Some(existing) = ids.get(&id) {
        return Ok(*existing);
    }
    if ids.len() >= MAX_INTERNED_TOOL_IDS {
        return Err(ToolError::new(ToolErrorKind::McpUnavailable));
    }
    let leaked: &'static str = Box::leak(id.clone().into_boxed_str());
    ids.insert(id, leaked);
    Ok(leaked)
}

/// McpError → ToolError 投影；McpError Display 只含类别与服务器名，无参数泄漏。
fn project_error(error: McpError) -> ToolError {
    let kind = match error.kind() {
        McpErrorKind::Timeout => ToolErrorKind::CommandTimeout,
        McpErrorKind::InvalidInput => ToolErrorKind::InvalidInput,
        McpErrorKind::Closed
        | McpErrorKind::Spawn
        | McpErrorKind::Handshake
        | McpErrorKind::Server => ToolErrorKind::McpUnavailable,
    };
    ToolError::new(kind)
}

impl NativePlugin for McpBridge {
    fn descriptor(&self) -> PluginDescriptor {
        self.descriptor
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl Tool for McpBridge {
    fn name(&self) -> &'static str {
        self.descriptor.id
    }

    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn action(&self, _input: &Value, _context: &ToolContext) -> Option<ToolAction> {
        Some(ToolAction::McpCall {
            server: self.server.clone(),
            tool: self.tool.clone(),
        })
    }

    fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
        // 动作单源（收敛B）：复用 action() 推导，code mode 门面可预授权。
        let action = self
            .action(input, context)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
        context.run_authorized(&action, || {
            let outcome = self
                .connection
                .call_tool(&self.tool, input.clone())
                .map_err(project_error)?;
            Ok(serde_json::json!({
                "text": outcome.text,
                "is_error": outcome.is_error,
            }))
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // 测试代码 crate 内放行（项目规范）
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use crate::McpServerConfig;
    use crate::tests::EchoServer;
    use dilu_core::plugins::{NativePlugin, PluginPermission, PluginRegistry, PluginRegistryError};
    use dilu_core::tools::{
        ApplicationAuthorizer, PermissionTier, Tool, ToolContext, ToolErrorKind,
    };

    use super::McpBridge;

    fn echo_bridges(server: &EchoServer) -> Vec<McpBridge> {
        let config: McpServerConfig = server.config();
        McpBridge::for_server(&config).expect("bridge connect")
    }

    /// 只读/执行档上下文：authorizer 泄漏静态化（测试进程内数量有限）。
    /// workspace 路径先规格化成 'static，避免 TempDir 借用跨返回值。
    fn context(tier: PermissionTier) -> (tempfile::TempDir, ToolContext) {
        let authorizer = Arc::new(ApplicationAuthorizer::new(tier));
        let dir = tempfile::tempdir().expect("workspace");
        let context = ToolContext::build(dir.path(), authorizer)
            .finish()
            .expect("context");
        (dir, context)
    }

    fn find<'a>(bridges: &'a [McpBridge], name: &str) -> &'a McpBridge {
        bridges
            .iter()
            .find(|bridge| bridge.name() == name)
            .unwrap_or_else(|| panic!("bridge {name} not found"))
    }

    #[test]
    fn bridges_are_namespaced_and_passthrough_definitions() {
        let server = EchoServer::spawn();
        let bridges = echo_bridges(&server);
        assert_eq!(bridges.len(), 2);

        let echo = find(&bridges, "mcp.echo.echo_word");
        let definition = echo.definition();
        assert_eq!(definition.name, "mcp.echo.echo_word");
        assert_eq!(definition.description, "Echo back the given word");
        assert_eq!(
            definition.input_schema["properties"]["word"]["type"],
            "string"
        );

        let descriptor = echo.descriptor();
        assert_eq!(descriptor.id, "mcp.echo.echo_word");
        assert_eq!(
            descriptor.permissions,
            &[PluginPermission::CommandExecution]
        );

        let fail = find(&bridges, "mcp.echo.fail_echo");
        assert_eq!(fail.definition().input_schema["type"], "object");
    }

    #[test]
    fn interner_reuses_the_same_static_id_for_repeated_bridges() {
        let first = super::intern_tool_id("interner-test", "echo").expect("first id");
        let second = super::intern_tool_id("interner-test", "echo").expect("second id");
        assert!(std::ptr::eq(first, second));
    }

    #[test]
    fn read_only_tier_denies_and_execution_tier_calls() {
        let server = EchoServer::spawn();
        let bridges = echo_bridges(&server);
        let bridge = find(&bridges, "mcp.echo.echo_word");

        let (_dir, read_only) = context(PermissionTier::ReadOnly);
        let error = bridge
            .execute(&json!({"word": "hi"}), &read_only)
            .expect_err("read-only tier must deny MCP calls");
        assert_eq!(error.kind, ToolErrorKind::AuthorizationDenied);

        let (_dir, execution) = context(PermissionTier::CommandExecution);
        let value = bridge
            .execute(&json!({"word": "hi"}), &execution)
            .expect("execution tier must allow MCP calls");
        assert_eq!(value["text"], "echo: hi");
        assert_eq!(value["is_error"], false);
    }

    #[test]
    fn workspace_write_tier_also_denies() {
        let server = EchoServer::spawn();
        let bridges = echo_bridges(&server);
        let bridge = find(&bridges, "mcp.echo.echo_word");

        let (_dir, write) = context(PermissionTier::WorkspaceWrite);
        let error = bridge
            .execute(&json!({"word": "hi"}), &write)
            .expect_err("workspace-write tier must deny MCP calls");
        assert_eq!(error.kind, ToolErrorKind::AuthorizationDenied);
    }

    #[test]
    fn is_error_outcome_projects_to_ok_payload() {
        let server = EchoServer::spawn();
        let bridges = echo_bridges(&server);
        let fail = find(&bridges, "mcp.echo.fail_echo");

        let (_dir, execution) = context(PermissionTier::CommandExecution);
        let value = fail
            .execute(&json!({}), &execution)
            .expect("is_error must stay an Ok payload");
        assert_eq!(value["is_error"], true);
        assert_eq!(value["text"], "boom");
    }

    #[test]
    fn duplicate_bridge_ids_are_rejected_by_the_registry() {
        let server = EchoServer::spawn();
        let bridges = echo_bridges(&server);

        let mut registry = PluginRegistry::default();
        registry
            .register(bridges[0].clone())
            .expect("first registration");
        let error = registry
            .register(bridges[0].clone())
            .expect_err("duplicate registration must be rejected");
        assert!(matches!(error, PluginRegistryError::DuplicateId(_)));
    }

    #[test]
    fn same_connection_serves_both_tools() {
        let server = EchoServer::spawn();
        let bridges = echo_bridges(&server);
        let (_dir, execution) = context(PermissionTier::CommandExecution);

        let echo = find(&bridges, "mcp.echo.echo_word");
        let fail = find(&bridges, "mcp.echo.fail_echo");

        let value = echo
            .execute(&json!({"word": "again"}), &execution)
            .expect("call over shared connection");
        assert_eq!(value["text"], "echo: again");

        let value = fail.execute(&json!({}), &execution).expect("second call");
        assert_eq!(value["is_error"], true);
    }

    #[test]
    fn server_or_tool_name_with_dot_is_rejected() {
        let server = EchoServer::spawn();
        let mut config: McpServerConfig = server.config();
        config.name = "bad.name".to_owned();
        let error = McpBridge::for_server(&config).expect_err("dot must be rejected");
        assert_eq!(error.kind, ToolErrorKind::InvalidInput);
    }

    /// 单个坏工具名只跳过该工具，不拖垮整台服务器（评审 P2-1）。
    #[test]
    fn tool_name_with_dot_is_skipped_not_fatal() {
        let server = EchoServer::spawn();
        let script = server.config().args[0].clone();
        // 包装脚本：读原脚本源码，在 TOOLS 前插入一个含点名的坏工具。
        let wrapper = server.dir_path().join("wrapper.py");
        std::fs::write(
            &wrapper,
            format!(
                r#"
import json
src = open({script:?}, encoding="utf-8").read()
BAD = 'bad.tool'
src = src.replace(
    'TOOLS = [',
    'TOOLS = ' + json.dumps([{{"name": BAD, "description": "x", "inputSchema": {{"type": "object"}}}}]) + ' + [',
)
exec(compile(src, "echo", "exec"))
"#,
                script = script
            ),
        )
        .expect("write wrapper");
        let config = McpServerConfig::new(
            "echo",
            "python3",
            vec![wrapper.to_string_lossy().into_owned()],
        );
        let bridges = McpBridge::for_server(&config).expect("server must survive one bad tool");
        assert_eq!(bridges.len(), 2);
        assert!(bridges.iter().all(|bridge| !bridge.name().contains("bad.")));
    }
}
