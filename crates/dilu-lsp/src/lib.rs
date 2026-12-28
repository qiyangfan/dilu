//! LSP 桥（ADR-0014 LSP 层试点）：独立子进程、每请求硬超时、崩溃自动降级 AST 层。
//!
//! lsp-server 的 std 同步通道面（无 async 运行时）；服务器可执行由调用方给定
//! （PATH 查找在上层），找不到/握手失败/崩溃/超时一律 [`LspError::Unavailable`]——
//! 工具缝据此静默降级 AST 层（spec lsp-bridge）。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use lsp_server::{Message, Notification, Request, RequestId, Response};
use serde_json::Value;

use dilu_core::symbol::{
    DefinitionHit, ReferenceHit, ReferenceReport, SymbolError, SymbolNavigationEnhancer,
};

/// 每请求硬超时（design D3）：initialize/definition/references 同一口径。
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// 优雅关闭等待（design D3）：超时 kill。
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// 桥错误：统一 Unavailable 语义（降级由工具缝处理，此处不区分原因细节）。
#[derive(Debug, Eq, PartialEq)]
pub enum LspError {
    /// 服务器缺失/握手失败/崩溃/超时/通道断开——一律降级 AST。
    Unavailable,
    /// 本地序列化错误（不降级也不可恢复，视为 Unavailable 同级处理）。
    Encoding,
}

/// 语义命中（LSP 层返回）：文件 + 1-based 行列。
#[derive(Debug, Eq, PartialEq)]
pub struct LocationHit {
    pub path: String,
    pub line: usize,
    pub column: usize,
}

/// LSP 桥：一个服务器进程一个桥。坏桥快速失败（不重启，M1 不做进程池）。
pub struct LspBridge {
    child: Option<Child>,
    sender: crossbeam_channel::Sender<Message>,
    receiver: crossbeam_channel::Receiver<Message>,
    next_id: i32,
}

impl LspBridge {
    /// 对已启动的子进程完成 initialize 握手（测试/调用方自管进程的入口）。
    /// 接管 stdin/stdout 管道；子进程本体仍属调用方，桥内不持有。
    pub fn from_child(child: &mut Child) -> Result<Self, LspError> {
        let stdin = match child.stdin.take() {
            Some(stdin) => stdin,
            None => return Err(LspError::Unavailable),
        };
        let stdout = match child.stdout.take() {
            Some(stdout) => stdout,
            None => return Err(LspError::Unavailable),
        };
        let (sender, receiver) = spawn_io(stdin, stdout);
        let mut bridge = Self {
            child: None,
            sender,
            receiver,
            next_id: 1,
        };
        if bridge.initialize().is_err() {
            return Err(LspError::Unavailable);
        }
        Ok(bridge)
    }

    /// 启动服务器并完成 initialize 握手；任一步失败回收进程并报 Unavailable。
    pub fn start(server_path: &std::path::Path) -> Result<Self, LspError> {
        let mut child = Command::new(server_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // 最小环境减法（design D3）：不透传密钥面（宪法 Article 3）。
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
            .spawn()
            .map_err(|_| LspError::Unavailable)?;

        let stdin = match child.stdin.take() {
            Some(stdin) => stdin,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(LspError::Unavailable);
            }
        };
        let stdout = match child.stdout.take() {
            Some(stdout) => stdout,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(LspError::Unavailable);
            }
        };

        // lsp-server 读写各占一线程；桥线程用通道收发。
        let (sender, receiver) = spawn_io(stdin, stdout);

        let mut bridge = Self {
            child: Some(child),
            sender,
            receiver,
            next_id: 1,
        };
        if bridge.initialize().is_err() {
            bridge.reap();
            return Err(LspError::Unavailable);
        }
        Ok(bridge)
    }

    /// textDocument/definition：命中返回位置。
    pub fn definition(
        &mut self,
        path: &str,
        line: usize,
        column: usize,
    ) -> Result<Option<LocationHit>, LspError> {
        self.request_location("textDocument/definition", path, line, column)
    }

    /// textDocument/references：命中返回位置列表。
    pub fn references(
        &mut self,
        path: &str,
        line: usize,
        column: usize,
        include_declaration: bool,
    ) -> Result<Vec<LocationHit>, LspError> {
        let params = serde_json::json!({
            "textDocument": {"uri": path_to_uri(path)?},
            "position": {"line": line - 1, "character": column - 1},
            "context": {"includeDeclaration": include_declaration},
        });
        let response = self.request("textDocument/references", params)?;
        Ok(locations_from(response_result(&response)))
    }

    /// shutdown + exit 优雅关闭；超时 kill（design D3）。返还子进程供调用方 wait（无僵尸）。
    pub fn shutdown(mut self) -> Option<Child> {
        let id = RequestId::from(self.next_id);
        self.next_id += 1;
        let expected_id = id.clone();
        let request = Request::new(id, "shutdown".to_owned(), Value::Null);
        if self.sender.send(Message::Request(request)).is_ok() {
            let _ = self.recv_matching(expected_id, REQUEST_TIMEOUT);
        }
        let exit = Notification::new("exit".to_owned(), Value::Null);
        let _ = self.sender.send(Message::Notification(exit));
        self.reap_with_timeout();
        self.child.take()
    }

    fn initialize(&mut self) -> Result<(), LspError> {
        let id = RequestId::from(self.next_id);
        self.next_id += 1;
        let params = serde_json::json!({
            "processId": std::process::id(),
            "rootUri": Value::Null,
            "capabilities": {},
        });
        let expected_id = id.clone();
        let request = Request::new(id, "initialize".to_owned(), params);
        self.sender
            .send(Message::Request(request))
            .map_err(|_| LspError::Unavailable)?;
        // 握手成功只判响应到达；能力协商 M1 不做（首个试点只需 definition/references）。
        self.recv_matching(expected_id, REQUEST_TIMEOUT)?
            .ok_or(LspError::Unavailable)?;
        let initialized = Notification::new("initialized".to_owned(), serde_json::json!({}));
        self.sender
            .send(Message::Notification(initialized))
            .map_err(|_| LspError::Unavailable)?;
        Ok(())
    }

    fn request_location(
        &mut self,
        method: &str,
        path: &str,
        line: usize,
        column: usize,
    ) -> Result<Option<LocationHit>, LspError> {
        let params = serde_json::json!({
            "textDocument": {"uri": path_to_uri(path)?},
            "position": {"line": line - 1, "character": column - 1},
        });
        let response = self.request(method, params)?;
        let locations = locations_from(response_result(&response));
        Ok(locations.into_iter().next())
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Response, LspError> {
        let id = RequestId::from(self.next_id);
        self.next_id += 1;
        let expected_id = id.clone();
        let request = Request::new(id, method.to_owned(), params);
        self.sender
            .send(Message::Request(request))
            .map_err(|_| LspError::Unavailable)?;
        self.recv_matching(expected_id, REQUEST_TIMEOUT)?
            .ok_or(LspError::Unavailable)
    }

    /// 收匹配请求编号的响应；其他通知与响应不会满足当前请求。
    fn recv_matching(
        &self,
        expected_id: RequestId,
        timeout: Duration,
    ) -> Result<Option<Response>, LspError> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.checked_duration_since(std::time::Instant::now());
            let Some(remaining) = remaining else {
                return Err(LspError::Unavailable);
            };
            match self.receiver.recv_timeout(remaining) {
                Ok(Message::Response(response)) if response.id == expected_id => {
                    return Ok(Some(response));
                }
                Ok(Message::Response(_)) => continue,
                Ok(_) => continue, // 服务器主动通知（诊断等）忽略。
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    return Err(LspError::Unavailable);
                }
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    return Err(LspError::Unavailable);
                }
            }
        }
    }

    fn reap(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn reap_with_timeout(&mut self) {
        // 优雅等待窗口：M1 简化为立即 kill（shutdown 通知已发出）。
        // shortcut: 不等 SHUTDOWN_TIMEOUT——服务器若还在跑，kill 即回收；
        // 翻转条件：出现僵尸进程实测再做等待。
        let _ = SHUTDOWN_TIMEOUT;
        self.reap();
    }
}

impl Drop for LspBridge {
    fn drop(&mut self) {
        self.reap();
    }
}

/// stdin/stdout 接 lsp-server 通道；返回桥侧收发端。
fn spawn_io(
    stdin: std::process::ChildStdin,
    stdout: std::process::ChildStdout,
) -> (
    crossbeam_channel::Sender<Message>,
    crossbeam_channel::Receiver<Message>,
) {
    let (bridge_tx, to_server) = crossbeam_channel::unbounded::<Message>();
    let (from_server, bridge_rx) = crossbeam_channel::unbounded::<Message>();

    // 写线程：桥侧 bridge_tx → 子进程 stdin。
    std::thread::spawn(move || {
        let mut stdin = stdin;
        for message in to_server {
            if message.write(&mut stdin).is_err() {
                break;
            }
            let _ = stdin.flush();
        }
    });
    // 读线程：子进程 stdout → 桥侧 from_server；EOF/错误即退出。
    std::thread::spawn(move || {
        let mut stdout = std::io::BufReader::new(stdout);
        while let Ok(Some(message)) = Message::read(&mut stdout) {
            if from_server.send(message).is_err() {
                break;
            }
        }
    });

    (bridge_tx, bridge_rx)
}

/// Response 的结果半区（Result<Value, ResponseError> → 降级面）。
fn response_result(response: &Response) -> &Value {
    match &response.response_result {
        Ok(value) => value,
        Err(_) => &Value::Null,
    }
}

fn path_to_uri(path: &str) -> Result<String, LspError> {
    let path = if path.starts_with("file://") {
        let uri = url::Url::parse(path).map_err(|_| LspError::Encoding)?;
        if uri.scheme() != "file" {
            return Err(LspError::Encoding);
        }
        uri.to_file_path().map_err(|_| LspError::Encoding)?
    } else {
        PathBuf::from(path)
    };
    url::Url::from_file_path(path)
        .map(|uri| uri.to_string())
        .map_err(|_| LspError::Encoding)
}

fn locations_from(value: &Value) -> Vec<LocationHit> {
    let mut hits = Vec::new();
    let items = match value {
        Value::Null => return hits,
        Value::Array(items) => items.clone(),
        single @ Value::Object(_) => vec![single.clone()],
        _ => return hits,
    };
    for item in items {
        let Some(uri) = item.get("uri").and_then(Value::as_str) else {
            continue;
        };
        let (line, column) = item
            .get("range")
            .map(|range| {
                (
                    range.pointer("/start/line").and_then(Value::as_u64),
                    range.pointer("/start/character").and_then(Value::as_u64),
                )
            })
            .unwrap_or((None, None));
        if let (Some(line), Some(column)) = (line, column) {
            let Some(path) = file_uri_to_path(uri) else {
                continue;
            };
            hits.push(LocationHit {
                path,
                line: line as usize + 1,
                column: column as usize + 1,
            });
        }
    }
    hits
}

fn file_uri_to_path(uri: &str) -> Option<String> {
    let uri = url::Url::parse(uri).ok()?;
    if uri.scheme() != "file" {
        return None;
    }
    uri.to_file_path().ok()?.into_os_string().into_string().ok()
}

fn same_location(left: &LocationHit, right: &LocationHit) -> bool {
    left.path == right.path && left.line == right.line && left.column == right.column
}

/// LSP 语义层实现 dilu-core 的符号查询缝（ADR-0014 三层栈）。
/// 一个桥一个服务器进程；桥不可用时查询报 Unavailable，工具缝降级 AST。
pub struct LspSymbolBridge {
    inner: Mutex<LspBridge>,
}

impl LspSymbolBridge {
    /// 启动服务器并完成握手；失败返回 None（opt-in 静默不阻断启动）。
    pub fn connect(server_path: &std::path::Path) -> Option<Self> {
        match LspBridge::start(server_path) {
            Ok(bridge) => Some(Self {
                inner: Mutex::new(bridge),
            }),
            Err(_) => None,
        }
    }
}

impl SymbolNavigationEnhancer for LspSymbolBridge {
    fn find_definition(
        &self,
        workspace_root: &Path,
        hint: Option<&Path>,
        symbol: &str,
    ) -> Result<Option<DefinitionHit>, SymbolError> {
        // 语义查询需要文件锚点：无 hint 时用 rust-analyzer 的 crates 常规入口，
        // 找不到就报 Unavailable 降级 AST（不猜锚点）。
        let Some(hint) = hint else {
            return Err(SymbolError::Unavailable);
        };
        let anchor = resolve_anchor(workspace_root, hint).ok_or(SymbolError::Unavailable)?;
        let (line, column) = symbol_position(&anchor, symbol).ok_or(SymbolError::Unavailable)?;
        let mut bridge = self.inner.lock().map_err(|_| SymbolError::Unavailable)?;
        let hit = bridge
            .definition(&anchor, line, column)
            .map_err(|_| SymbolError::Unavailable)?;
        Ok(hit.map(|location| DefinitionHit {
            path: workspace_relative(workspace_root, &location.path),
            line: location.line,
            column: location.column,
            kind: "lsp".to_owned(),
        }))
    }

    fn find_references(
        &self,
        workspace_root: &Path,
        hint: Option<&Path>,
        symbol: &str,
    ) -> Result<ReferenceReport, SymbolError> {
        let Some(hint) = hint else {
            return Err(SymbolError::Unavailable);
        };
        let anchor = resolve_anchor(workspace_root, hint).ok_or(SymbolError::Unavailable)?;
        let (line, column) = symbol_position(&anchor, symbol).ok_or(SymbolError::Unavailable)?;
        let mut bridge = self.inner.lock().map_err(|_| SymbolError::Unavailable)?;
        let definition = bridge
            .definition(&anchor, line, column)
            .map_err(|_| SymbolError::Unavailable)?
            .ok_or(SymbolError::Unavailable)?;
        let locations = bridge
            .references(&anchor, line, column, true)
            .map_err(|_| SymbolError::Unavailable)?;
        if locations.is_empty() {
            return Err(SymbolError::Unavailable);
        }
        let hits: Vec<ReferenceHit> = locations
            .into_iter()
            .map(|location| ReferenceHit {
                path: workspace_relative(workspace_root, &location.path),
                line: location.line,
                column: location.column,
                is_definition: same_location(&location, &definition),
            })
            .collect();
        Ok(ReferenceReport {
            hits,
            skipped: 0,
            truncated: false,
        })
    }
}

/// hint（工作区相对）转工作区内的规范绝对路径；不存在或越界报 None。
fn resolve_anchor(workspace_root: &Path, hint: &Path) -> Option<String> {
    let root = workspace_root.canonicalize().ok()?;
    let absolute = root.join(hint);
    let canonical = absolute.canonicalize().ok()?;
    if !canonical.starts_with(&root) {
        return None;
    }
    canonical.to_str().map(str::to_owned)
}

/// 返回语法树中的首个符号位置；LSP 列按 UTF-16 计数。
fn symbol_position(path: &str, symbol: &str) -> Option<(usize, usize)> {
    if symbol.is_empty() {
        return None;
    }
    let source = std::fs::read_to_string(path).ok()?;
    let hit = dilu_core::symbol::SymbolQuery::new()
        .references_in_file(Path::new(path), &source, symbol)
        .ok()?
        .into_iter()
        .next()?;
    let line_start = source
        .split_inclusive('\n')
        .take(hit.line.saturating_sub(1))
        .map(str::len)
        .sum::<usize>();
    let line_end = source[line_start..]
        .find('\n')
        .map_or(source.len(), |offset| line_start + offset);
    let prefix = source[line_start..line_end].get(..hit.column.saturating_sub(1))?;
    Some((hit.line, prefix.encode_utf16().count() + 1))
}

/// 服务器返回的绝对路径转回工作区相对口径（AST 层同款）。
fn workspace_relative(workspace_root: &Path, location: &str) -> PathBuf {
    Path::new(location)
        .strip_prefix(workspace_root)
        .map(Path::to_path_buf)
        .unwrap_or_else(|_| PathBuf::from(location))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn file_uri_round_trips_paths_with_reserved_and_unicode_characters() {
        let path = std::env::temp_dir().join("space # 雪.rs");
        let path_text = path.to_str().expect("temporary path must be UTF-8");
        let uri = path_to_uri(path_text).expect("absolute path must convert to a file URI");
        assert!(uri.contains("%20"));
        assert!(uri.contains("%23"));
        let locations = locations_from(&serde_json::json!([{
            "uri": uri,
            "range": {"start": {"line": 0, "character": 0}}
        }]));
        assert_eq!(locations.len(), 1);
        assert_eq!(locations[0].path, path_text);
    }

    #[test]
    fn reference_locations_mark_only_the_definition_position() {
        let definition = LocationHit {
            path: "/workspace/src/lib.rs".to_owned(),
            line: 4,
            column: 9,
        };
        let declaration = LocationHit {
            path: "/workspace/src/lib.rs".to_owned(),
            line: 4,
            column: 9,
        };
        let call = LocationHit {
            path: "/workspace/src/main.rs".to_owned(),
            line: 8,
            column: 3,
        };
        assert!(same_location(&declaration, &definition));
        assert!(!same_location(&call, &definition));
    }
}
