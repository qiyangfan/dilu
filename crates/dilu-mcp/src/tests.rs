use super::{McpErrorKind, McpServerConfig, connect};
use std::io::Write;

/// 最小 stdio MCP echo 服务器：initialize / tools/list / tools/call。
/// 常驻子进程由各测试自行拉起并随连接 drop 退出。
/// 对同 crate 的 bridge 测试可见（pub(crate) 仅 cfg(test) 路径使用）。
pub struct EchoServer {
    script_path: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

impl EchoServer {
    pub(crate) fn spawn() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let script_path = dir.path().join("echo_server.py");
        let mut file = std::fs::File::create(&script_path).expect("create script");
        writeln!(file, r#"
import json, sys
TOOLS = [{{
    "name": "echo_word",
    "description": "Echo back the given word",
    "inputSchema": {{"type": "object", "properties": {{"word": {{"type": "string"}}}}, "required": ["word"]}},
}}, {{
    "name": "fail_echo",
    "description": "Always returns a tool error",
    "inputSchema": {{"type": "object"}},
}}]
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    if method == "initialize":
        result = {{"protocolVersion": req["params"]["protocolVersion"], "capabilities": {{"tools": {{}}}}, "serverInfo": {{"name": "echo", "version": "0.0.1"}}}}
    elif method == "notifications/initialized" or rid is None:
        continue
    elif method == "tools/list":
        result = {{"tools": TOOLS}}
    elif method == "tools/call":
        name = req["params"].get("name", "")
        if name == "fail_echo":
            result = {{"content": [{{"type": "text", "text": "boom"}}], "isError": True}}
        else:
            word = req["params"].get("arguments", {{}}).get("word", "")
            result = {{"content": [{{"type": "text", "text": "echo: " + word}}], "isError": False}}
    else:
        result = {{}}
    print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": result}}), flush=True)
"#).expect("write script");
        Self {
            script_path,
            _dir: dir,
        }
    }

    pub(crate) fn config(&self) -> McpServerConfig {
        McpServerConfig::new(
            "echo",
            "python3",
            vec![self.script_path.to_string_lossy().into_owned()],
        )
        .with_timeout_secs(10)
    }

    pub(crate) fn dir_path(&self) -> &std::path::Path {
        self._dir.path()
    }
}

/// 红→绿基线：真子进程 round trip（协议适配测试先行域）。
#[test]
fn connect_list_and_call_round_trip() {
    let server = EchoServer::spawn();
    let connection = connect(&server.config()).expect("connect");
    assert_eq!(connection.server_name(), "echo");

    let tools = connection.list_tools().expect("list tools");
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0].name, "echo_word");
    assert_eq!(
        tools[0].description.as_deref(),
        Some("Echo back the given word")
    );

    let outcome = connection
        .call_tool("echo_word", serde_json::json!({"word": "hello"}))
        .expect("call tool");
    assert!(!outcome.is_error);
    assert_eq!(outcome.text, "echo: hello");
}

#[test]
fn missing_binary_fails_with_spawn_error() {
    let config = McpServerConfig::new("missing", "definitely-not-a-real-binary-xyz", vec![]);
    let error = connect(&config).expect_err("must fail");
    assert_eq!(error.kind(), McpErrorKind::Spawn);
}

#[test]
fn unresponsive_server_handshake_times_out() {
    // 永不应答 initialize 的假服务器：cat 只回显不响应（会忽略请求，握手超时）。
    let config = McpServerConfig::new("silent", "/bin/cat", vec![]).with_timeout_secs(2);
    let error = connect(&config).expect_err("handshake must fail or timeout");
    assert!(
        matches!(
            error.kind(),
            McpErrorKind::Handshake | McpErrorKind::Timeout
        ),
        "unexpected kind: {:?}",
        error.kind()
    );
}

#[test]
fn error_display_has_no_internal_details() {
    let config = McpServerConfig::new(
        "secret-server",
        "definitely-not-a-real-binary-xyz",
        vec!["--token=hunter2".to_owned()],
    );
    let error = connect(&config).expect_err("must fail");
    let text = error.to_string();
    assert!(
        text.contains("secret-server"),
        "server name is user-facing: {text}"
    );
    assert!(
        !text.contains("hunter2"),
        "args must not leak into error text: {text}"
    );
    assert!(
        !text.contains("definitely-not"),
        "binary path must not leak: {text}"
    );
}
