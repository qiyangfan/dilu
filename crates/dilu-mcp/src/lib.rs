//! MCP 客户端薄封装（ADR-0006）：rmcp 类型不泄漏出本 crate 公共 API。
//!
//! 边界纪律：
//! - 对外只暴露 [`McpConnection`]、[`McpToolDescriptor`]、[`McpToolOutcome`]、[`McpError`]；
//!   rmcp/tokio 类型一律止步于模块内部。
//! - 协议版本随 SDK 钉死（Cargo.toml `=3.17.0`），升级前必跑互操作回归（GATES 供应链）。
//! - stdio 子进程是唯一传输；命令与参数由配置显式给出，不做 shell 解析。

use std::fmt;
use std::sync::Arc;

use serde_json::{Map, Value};

/// MCP 工具在 dilu 工具面上的命名空间前缀。
pub const MCP_TOOL_PREFIX: &str = "mcp.";

/// list_tools 单页请求的超时上限：元数据枚举应快速返回，30 秒足够。
const LIST_TOOLS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// 单服务器工具数与名称长度上限：限制不可信服务器对注册表和常驻名称的占用。
const MAX_MCP_TOOLS_PER_SERVER: usize = 1024;
const MAX_MCP_TOOL_NAME_BYTES: usize = 256;

/// call_tool 单次请求的超时上限：工具执行涉及外部 IO 与子进程，耗时可能远超元数据查询，故更宽。
#[cfg(not(test))]
const CALL_TOOL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
#[cfg(test)]
const CALL_TOOL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

mod bridge;
pub use bridge::{McpBridge, McpServerConnection};

/// 与一个 MCP 服务器的活动连接。
///
/// drop 语义（源码级证据，rmcp 升级时的回归检查锚点）：`TokioChildProcess`
/// 持有 `ChildWithCleanup`，其 `Drop` 显式 kill 子进程（rmcp
/// `transport/child_process.rs`，注释明言 kill 而非 start_kill 以避免僵尸）；
/// 本结构 drop 连接即回收 MCP 子进程，无僵尸窗口。子进程 pid 在本层不可
/// 观测（TokioChildProcess 字段私有），故以源码证据钉住而非运行时断言。
pub struct McpConnection {
    inner: McpInner,
    server_name: String,
}

enum McpInner {
    /// rmcp client 由 tokio 驱动，连接句柄须在 runtime 内使用；这里持有一个
    /// 独立 runtime，让 dilu 主线程无需全局 tokio。RunningService 具体类型
    /// 参数随 rmcp 版本变化，Debug 手写不暴露内部类型。
    Live {
        runtime: Arc<tokio::runtime::Runtime>,
        client: Arc<
            tokio::sync::Mutex<
                rmcp::service::RunningService<rmcp::RoleClient, rmcp::model::ClientConfig>,
            >,
        >,
    },
}

impl fmt::Debug for McpConnection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("McpConnection")
            .field("server_name", &self.server_name)
            .finish()
    }
}

/// MCP 工具描述（dilu 侧投影；不含 rmcp 类型）。
#[derive(Debug, Clone, PartialEq)]
pub struct McpToolDescriptor {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Value,
}

/// MCP 工具调用结果（dilu 侧投影）。
#[derive(Debug, Clone, PartialEq)]
pub struct McpToolOutcome {
    /// 拼接后的文本内容；结构化结果并入文本无法表达时为 None。
    pub text: String,
    pub is_error: bool,
}

/// MCP 错误（对外类型；不带 rmcp 类型，文本只含类别与服务器名）。
#[derive(Debug, Clone, PartialEq)]
pub struct McpError {
    kind: McpErrorKind,
    server_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpErrorKind {
    /// 子进程启动失败（二进制不存在等）。
    Spawn,
    /// initialize 握手失败或超时。
    Handshake,
    /// 请求超时。
    Timeout,
    /// 服务器返回错误或响应不可解析。
    Server,
    /// 客户端输入校验失败（如参数不是 JSON 对象）。
    InvalidInput,
    /// 连接已不可用。
    Closed,
}

impl McpError {
    fn new(kind: McpErrorKind, server_name: impl Into<String>) -> Self {
        Self {
            kind,
            server_name: server_name.into(),
        }
    }

    pub fn kind(&self) -> McpErrorKind {
        self.kind
    }

    pub fn server_name(&self) -> &str {
        &self.server_name
    }
}

impl fmt::Display for McpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let category = match self.kind {
            McpErrorKind::Spawn => "failed to spawn MCP server process",
            McpErrorKind::Handshake => "MCP initialize handshake failed",
            McpErrorKind::Timeout => "MCP request timed out",
            McpErrorKind::Server => "MCP server returned an error",
            McpErrorKind::InvalidInput => "MCP tool input is invalid",
            McpErrorKind::Closed => "MCP connection is closed",
        };
        write!(formatter, "{category} (server: {})", self.server_name)
    }
}

impl std::error::Error for McpError {}

/// 连接配置（调用方从自己的配置源构造；本 crate 不读环境）。
#[derive(Debug, Clone)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    /// 仅约束 initialize 握手的超时上限（秒）。连接建立后的每次请求不走本字段：
    /// list_tools 固定 `LIST_TOOLS_TIMEOUT`（30 秒），call_tool 固定 `CALL_TOOL_TIMEOUT`
    /// （60 秒）——后者更宽是因工具执行含外部 IO，耗时通常远超元数据查询。
    pub timeout_secs: u64,
}

impl McpServerConfig {
    pub fn new(name: impl Into<String>, command: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            name: name.into(),
            command: command.into(),
            args,
            timeout_secs: 30,
        }
    }

    pub fn with_timeout_secs(mut self, timeout_secs: u64) -> Self {
        self.timeout_secs = timeout_secs.max(1);
        self
    }
}

/// initialize 握手并建立连接；超时或失败返回 [`McpError`]。
pub fn connect(config: &McpServerConfig) -> Result<McpConnection, McpError> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .map_err(|_| McpError::new(McpErrorKind::Spawn, &config.name))?;

    let client = runtime.block_on(async {
        let command = CommandWrap::with_new(config.command.as_str(), |command| {
            for arg in &config.args {
                command.arg(arg);
            }
            // 服务器 stderr 不入模型上下文：管道丢弃，防日志泄漏凭据。
            command.stderr(std::process::Stdio::null());
            // 逐个摘除凭据变量（KEY/SECRET/TOKEN 段），保留其余环境——
            // 服务器常需要 PATH/HOME 正常运行（mcp-client design D5，宪法 Article 3）。
            for (name, _) in std::env::vars_os() {
                if dilu_core::tools::is_sensitive_environment_name(&name) {
                    command.env_remove(&name);
                }
            }
        });
        let (transport, _stderr) = match TokioChildProcess::builder(command).spawn() {
            Ok(pair) => pair,
            Err(_) => return Err(McpError::new(McpErrorKind::Spawn, &config.name)),
        };
        let client_info = rmcp::model::ClientConfig::new(
            rmcp::model::ClientCapabilities::default(),
            rmcp::model::Implementation::new("dilu", env!("CARGO_PKG_VERSION")),
        );
        // initialize 握手有界：外层 timeout 包裹，超时返回 Handshake。
        tokio::time::timeout(
            std::time::Duration::from_secs(config.timeout_secs),
            rmcp::service::serve_client(client_info, transport),
        )
        .await
        .map_err(|_| McpError::new(McpErrorKind::Timeout, &config.name))?
        .map_err(|_| McpError::new(McpErrorKind::Handshake, &config.name))
    })?;

    Ok(McpConnection {
        inner: McpInner::Live {
            runtime: Arc::new(runtime),
            client: Arc::new(tokio::sync::Mutex::new(client)),
        },
        server_name: config.name.clone(),
    })
}

impl McpConnection {
    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    /// 列出服务器工具（分页拉全）；失败返回 [`McpErrorKind::Server`]。
    pub fn list_tools(&self) -> Result<Vec<McpToolDescriptor>, McpError> {
        let McpInner::Live { runtime, client } = &self.inner;
        let server_name = self.server_name.clone();
        runtime.block_on(async {
            let client = client.lock().await;
            let mut cursor = None;
            let mut tools = Vec::new();
            // 上限 64 页（rmcp DEFAULT_LIST_ALL_MAX_PAGES 同值）：恶意 nextCursor 不至于拖死调用方。
            for _ in 0..64 {
                let params = cursor.map(|next_cursor| {
                    rmcp::model::PaginatedRequestParams::default().with_cursor(Some(next_cursor))
                });
                let page = tokio::time::timeout(LIST_TOOLS_TIMEOUT, client.list_tools(params))
                    .await
                    .map_err(|_| McpError::new(McpErrorKind::Timeout, server_name.as_str()))?
                    .map_err(|_| McpError::new(McpErrorKind::Server, server_name.as_str()))?;
                if tools.len().saturating_add(page.tools.len()) > MAX_MCP_TOOLS_PER_SERVER {
                    return Err(McpError::new(McpErrorKind::Server, server_name.as_str()));
                }
                for tool in &page.tools {
                    if tool.name.len() > MAX_MCP_TOOL_NAME_BYTES {
                        return Err(McpError::new(McpErrorKind::Server, server_name.as_str()));
                    }
                    tools.push(McpToolDescriptor {
                        name: tool.name.to_string(),
                        description: tool.description.as_ref().map(|d| d.to_string()),
                        input_schema: serde_json::to_value(&*tool.input_schema)
                            .unwrap_or(Value::Null),
                    });
                }
                match page.next_cursor {
                    Some(next) => cursor = Some(next),
                    None => return Ok(tools),
                }
            }
            Err(McpError::new(McpErrorKind::Server, server_name.as_str()))
        })
    }

    /// 调用服务器工具；`is_error=true` 的结果原样返回，由调用方决定降级。
    pub fn call_tool(&self, tool_name: &str, arguments: Value) -> Result<McpToolOutcome, McpError> {
        let McpInner::Live { runtime, client } = &self.inner;
        let server_name = self.server_name.clone();
        let arguments = match arguments {
            Value::Object(map) => map,
            Value::Null => Map::new(),
            other => {
                let _ = other;
                // 客户端输入校验失败，不是服务器错误（评审 P2-3）。
                return Err(McpError::new(McpErrorKind::InvalidInput, server_name));
            }
        };
        runtime.block_on(async move {
            let result = tokio::time::timeout(CALL_TOOL_TIMEOUT, async {
                let client = client.lock().await;
                let params =
                    CallToolRequestParams::new(tool_name.to_string()).with_arguments(arguments);
                client.call_tool(params).await
            })
            .await
            .map_err(|_| McpError::new(McpErrorKind::Timeout, server_name.as_str()))?
            .map_err(|_| McpError::new(McpErrorKind::Server, server_name.as_str()))?;
            Ok(McpToolOutcome {
                text: render_content(&result),
                is_error: result.is_error.unwrap_or(false),
            })
        })
    }
}

/// CallToolResult → 文本投影：text 块拼接；结构化内容有而文本空时序列化 JSON。
fn render_content(result: &rmcp::model::CallToolResult) -> String {
    let mut parts = Vec::new();
    for block in &result.content {
        if let Some(text) = block.as_text() {
            parts.push(text.text.clone());
        }
    }
    if parts.is_empty() {
        if let Some(value) = &result.structured_content {
            return value.to_string();
        }
        return String::new();
    }
    parts.join("\n")
}

use rmcp::model::CallToolRequestParams;
use rmcp::transport::{TokioChildProcess, child_process::process_wrap::tokio::CommandWrap};

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // 测试代码 crate 内放行（项目规范）
mod tests;
