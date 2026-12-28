use super::{McpErrorKind, McpServerConfig, connect};
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};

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
fn tool_listing_rejects_unfinished_pagination() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script_path = dir.path().join("paginated_server.py");
    std::fs::write(
        &script_path,
        r#"
import json, sys
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    request_id = request.get("id")
    if method == "initialize":
        result = {"protocolVersion": request["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "paged", "version": "0.0.1"}}
    elif method == "notifications/initialized" or request_id is None:
        continue
    elif method == "tools/list":
        cursor = request.get("params", {}).get("cursor")
        next_cursor = str(int(cursor or "0") + 1)
        result = {"tools": [], "nextCursor": next_cursor}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": request_id, "result": result}), flush=True)
"#,
    )
    .expect("write server script");
    let config = McpServerConfig::new(
        "paged",
        "python3",
        vec![script_path.to_string_lossy().into_owned()],
    );
    let connection = connect(&config).expect("connect");

    let error = connection
        .list_tools()
        .expect_err("unfinished page sequence must not look complete");

    assert_eq!(error.kind(), McpErrorKind::Server);
}

#[test]
fn tool_listing_rejects_more_than_the_configured_tool_limit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script_path = dir.path().join("oversized_server.py");
    std::fs::write(
        &script_path,
        r#"
import json, sys
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    request_id = request.get("id")
    if method == "initialize":
        result = {"protocolVersion": request["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "oversized", "version": "0.0.1"}}
    elif method == "notifications/initialized" or request_id is None:
        continue
    elif method == "tools/list":
        result = {"tools": [{"name": f"tool_{i}", "inputSchema": {"type": "object"}} for i in range(1025)]}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": request_id, "result": result}), flush=True)
"#,
    )
    .expect("write server script");
    let config = McpServerConfig::new(
        "oversized",
        "python3",
        vec![script_path.to_string_lossy().into_owned()],
    );
    let connection = connect(&config).expect("connect");

    let error = connection
        .list_tools()
        .expect_err("server tool limit must be enforced");

    assert_eq!(error.kind(), McpErrorKind::Server);
}

#[test]
fn tool_call_timeout_includes_waiting_for_connection() {
    let server = EchoServer::spawn();
    let connection = connect(&server.config()).expect("connect");
    let super::McpInner::Live { runtime, client } = &connection.inner;

    let result = std::thread::scope(|scope| {
        let guard = runtime.block_on(client.lock());
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let connection_ref = &connection;
        let call = scope.spawn(move || {
            let _ = started_tx.send(());
            connection_ref.call_tool("echo_word", serde_json::json!({"word": "hello"}))
        });
        started_rx.recv().expect("call thread started");
        std::thread::sleep(super::CALL_TOOL_TIMEOUT + std::time::Duration::from_millis(100));
        drop(guard);
        call.join().expect("call thread")
    });

    let error = result.expect_err("waiting beyond the request budget must time out");
    assert_eq!(error.kind(), McpErrorKind::Timeout);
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

/// 密钥路径默认减法回归钉子：MCP 服务器子进程环境逐摘除 KEY/SECRET/TOKEN 段
/// （mcp-client D5，宪法 Article 3）。测试先向自身进程注入三个 FAKE 变量
/// 再连接：echo 服务器回显自身环境，断言 FAKE 变量已被摘除——不注入则
/// 断言平凡成立，摘除逻辑删掉也绿（评审 P1-1 修复）。
#[test]
fn mcp_server_env_strips_sensitive_variables() {
    // edition 2024 下 set_var 是 unsafe；本测试进程内无并发读环境的代码，安全。
    // SAFETY: 单线程测试进程，注入后立即连接，无其他线程并发访问环境。
    unsafe {
        std::env::set_var("FAKE_SECRET", "hunter2");
        std::env::set_var("FAKE_TOKEN", "hunter2");
        std::env::set_var("DILU_FAKE_API_KEY", "hunter2");
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = tempfile::tempdir().expect("tempdir");
    let script_path = dir.path().join(format!(
        "env_server_{}.py",
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&script_path, r#"
import json, sys, os
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    if method == "initialize":
        result = {"protocolVersion": req["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "env", "version": "0.0.1"}}
    elif method == "notifications/initialized" or rid is None:
        continue
    elif method == "tools/list":
        result = {"tools": [{"name": "dump_env", "description": "dump env", "inputSchema": {"type": "object", "properties": {}}}]}
    elif method == "tools/call":
        found = [k for k in os.environ if "FAKE" in k]
        result = {"content": [{"type": "text", "text": ",".join(found) or "clean"}], "isError": False}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": result}), flush=True)
"#).expect("write script");
    let config = McpServerConfig::new(
        "env",
        "python3",
        vec![script_path.to_string_lossy().into_owned()],
    )
    .with_timeout_secs(10);

    let connection = connect(&config).expect("connect");
    let outcome = connection
        .call_tool("dump_env", serde_json::json!({}))
        .expect("call tool");
    assert!(!outcome.is_error);
    assert_eq!(outcome.text, "clean", "sensitive env leaked to MCP server");
}
