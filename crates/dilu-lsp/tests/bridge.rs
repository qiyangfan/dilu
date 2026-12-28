//! lsp-bridge 测试：假语言服务器 stub + 崩溃降级（spec 四 Requirement 场景）。
//!
//! 假服务器是一个真实子进程：手写 LSP 帧应答 initialize / definition，
//! 可配置为「不应答」（超时场景）与「崩溃退出」（降级/回收场景）。

use std::io::Write;
use std::process::{Command, Stdio};
use std::thread;

use dilu_core::symbol::SymbolNavigationEnhancer;
use dilu_lsp::{LocationHit, LspBridge, LspError, LspSymbolBridge, REQUEST_TIMEOUT};

/// harness=false 入口：带 --stub-mode 时是 stub 服务器进程，否则跑正常测试。
fn main() {
    if !maybe_run_stub() {
        run_tests();
    }
}

/// 顺序跑三个场景；失败以非零退出（harness=false 自报结果）。
fn run_tests() {
    let cases: [(&str, fn()); 5] = [
        (
            "bridge_answers_definition_from_stub",
            t_bridge_answers_definition_from_stub,
        ),
        (
            "stalled_server_times_out_unavailable",
            t_stalled_server_times_out_unavailable,
        ),
        (
            "crashed_server_degrades_and_leaves_no_zombie",
            t_crashed_server_degrades_and_leaves_no_zombie,
        ),
        (
            "wrong_response_id_is_ignored",
            t_wrong_response_id_is_ignored,
        ),
        (
            "symbol_bridge_uses_named_symbol_position",
            t_symbol_bridge_uses_named_symbol_position,
        ),
    ];
    let mut failed = 0;
    for (name, case) in cases {
        print!("{name}: ");
        let _ = std::io::Write::flush(&mut std::io::stdout());
        // 每个用例独立 panic 兜底：捕获后继续，末尾汇总退出码。
        let result = std::panic::catch_unwind(case);
        match result {
            Ok(()) => println!("ok"),
            Err(_) => {
                println!("FAILED");
                failed += 1;
            }
        }
    }
    if failed > 0 {
        eprintln!("{failed} test(s) failed");
        std::process::exit(1);
    }
    println!("5 test(s) passed");
}

/// 假服务器行为开关（argv[1]）。
enum StubMode {
    /// 正常应答 initialize + definition。
    Answer,
    /// 应答 initialize 后对 definition 永不应答（测硬超时）。
    StallAfterInit,
    /// definition 使用错误请求编号应答。
    WrongResponseId,
    /// 符号位置が期待値と一致したときだけ応答する。
    SymbolPosition,
    /// 应答 initialize 后立即崩溃退出（测降级与回收）。
    CrashAfterInit,
}

/// 手写一帧 LSP 消息（Content-Length 头 + JSON 体）。
fn frame(body: &str) -> String {
    format!("Content-Length: {}\r\n\r\n{}", body.len(), body)
}

/// 假语言服务器主循环：读请求，按模式应答。
/// 读一个完整 LSP 帧：Content-Length 头 + 空行 + 定长 JSON 体。
/// 按 byte 精确读（lines() 会因管道缓冲把整帧囤到 EOF 才吐出，握手必挂）。
/// 主测试进程不调它（只在 stub 分支用），allow 压死代码告警。
#[allow(dead_code, unused_imports)]
fn read_frame(reader: &mut impl std::io::BufRead) -> Option<String> {
    use std::io::BufRead as _;
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).ok()?;
        if n == 0 {
            return None; // EOF
        }
        let header = line.trim_end();
        if header.is_empty() {
            let len = content_length?;
            let mut buf = vec![0u8; len];
            reader.read_exact(&mut buf).ok()?;
            return Some(String::from_utf8_lossy(&buf).into_owned());
        }
        if let Some(rest) = header.strip_prefix("Content-Length: ") {
            content_length = rest.trim().parse().ok();
        }
    }
}

/// 假语言服务器主循环：读请求，按模式应答。
fn stub_main(mode: StubMode) {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // 集成测试豁免（GATES 测试口径）
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    let mut initialized = false;
    let mut reader = stdin.lock();
    while let Some(line) = read_frame(&mut reader) {
        let is_definition = line.contains("textDocument/definition");
        let is_references = line.contains("textDocument/references");
        let is_shutdown = line.contains("\"shutdown\"");
        if line.contains("\"initialize\"") {
            let _ = write!(
                stdout,
                "{}",
                frame(r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#)
            );
            let _ = stdout.flush();
            initialized = true;
            continue;
        }
        if is_shutdown {
            let _ = write!(
                stdout,
                "{}",
                frame(r#"{"jsonrpc":"2.0","id":2,"result":null}"#)
            );
            let _ = stdout.flush();
            continue;
        }
        if (is_definition || is_references) && initialized {
            match mode {
                StubMode::Answer => {
                    let _ = write!(
                        stdout,
                        "{}",
                        frame(
                            r#"{"jsonrpc":"2.0","id":2,"result":[{"uri":"file:///w/src/main.rs","range":{"start":{"line":9,"character":5},"end":{"line":9,"character":9}}}]}"#
                        )
                    );
                    let _ = stdout.flush();
                }
                StubMode::WrongResponseId => {
                    let _ = write!(
                        stdout,
                        "{}",
                        frame(
                            r#"{"jsonrpc":"2.0","id":99,"result":[{"uri":"file:///w/src/main.rs","range":{"start":{"line":9,"character":5},"end":{"line":9,"character":9}}}]}"#
                        )
                    );
                    let _ = stdout.flush();
                }
                StubMode::StallAfterInit => {
                    // 永不应答：让桥的超时路径触发。
                    loop {
                        thread::sleep(REQUEST_TIMEOUT);
                    }
                }
                StubMode::CrashAfterInit => {
                    // 模拟崩溃：立即退出（stderr 写脏数据模拟真实崩溃现场）。
                    let _ = writeln!(std::io::stderr(), "stub panic: simulated crash");
                    std::process::exit(101);
                }
                StubMode::SymbolPosition => {
                    let request: serde_json::Value =
                        serde_json::from_str(&line).expect("symbol request JSON");
                    let id = request["id"].clone();
                    let uri = request["params"]["textDocument"]["uri"]
                        .as_str()
                        .expect("document URI");
                    let position = &request["params"]["position"];
                    let matches_symbol = position["line"].as_u64() == Some(2)
                        && position["character"].as_u64() == Some(8);
                    let result = if matches_symbol {
                        serde_json::json!([{
                            "uri": uri,
                            "range": {
                                "start": {"line": 2, "character": 8},
                                "end": {"line": 2, "character": 14}
                            }
                        }])
                    } else if is_definition {
                        serde_json::Value::Null
                    } else {
                        serde_json::json!([])
                    };
                    let response = serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": result
                    });
                    let _ = write!(stdout, "{}", frame(&response.to_string()));
                    let _ = stdout.flush();
                }
            }
        }
    }
}

/// 把 stub 作为自身测试二进制的子进程再启一份（复用当前 exe 免编译工具链）。
fn spawn_stub(mode_flag: &str) -> std::process::Child {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // 集成测试豁免（GATES 测试口径）
    // libtest 参数用 "--" 分隔（否则 unrecognized option）；zzz 过滤参数不匹配任何测试。
    let exe = std::env::current_exe().expect("test exe path");
    Command::new(exe)
        .arg("--exact")
        .arg("zzz_matches_nothing")
        .arg("--")
        .arg("--stub-mode")
        .arg(mode_flag)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn stub")
}

/// 测试二进制同时充当 stub 入口：带 --stub-mode 时进入 stub 分支。
fn maybe_run_stub() -> bool {
    let raw: Vec<String> = std::env::args().collect();
    if let Some(pos) = raw.iter().position(|a| a == "--stub-mode") {
        let mode = raw.get(pos + 1).map(String::as_str).unwrap_or("answer");
        match mode {
            "stall" => stub_main(StubMode::StallAfterInit),
            "crash" => stub_main(StubMode::CrashAfterInit),
            "wrong-id" => stub_main(StubMode::WrongResponseId),
            "symbol-position" => stub_main(StubMode::SymbolPosition),
            _ => stub_main(StubMode::Answer),
        }
        return true;
    }
    false
}

fn t_bridge_answers_definition_from_stub() {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // 集成测试豁免（GATES 测试口径）
    if maybe_run_stub() {
        return;
    }
    let mut child = spawn_stub("answer");
    // 等 stub 就绪（stdin/stdout 已接管，握手本身就是就绪探测）。
    let mut bridge = LspBridge::from_child(&mut child).expect("handshake");
    let hit = bridge
        .definition("/w/src/call.rs", 10, 6)
        .expect("definition");
    assert_eq!(
        hit,
        Some(LocationHit {
            path: "/w/src/main.rs".to_owned(),
            line: 10,
            column: 6,
        })
    );
    if let Some(mut child) = bridge.shutdown() {
        let _ = child.wait();
    }
}

fn t_stalled_server_times_out_unavailable() {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // 集成测试豁免（GATES 测试口径）
    if maybe_run_stub() {
        return;
    }
    let mut child = spawn_stub("stall");
    let mut bridge = LspBridge::from_child(&mut child).expect("handshake");
    let started = std::time::Instant::now();
    let err = bridge
        .definition("/w/src/main.rs", 1, 1)
        .expect_err("timeout");
    assert_eq!(err, LspError::Unavailable);
    assert!(started.elapsed() >= REQUEST_TIMEOUT - std::time::Duration::from_millis(200));
    if let Some(mut child) = bridge.shutdown() {
        let _ = child.wait();
    }
}

fn t_crashed_server_degrades_and_leaves_no_zombie() {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // 集成测试豁免（GATES 测试口径）
    if maybe_run_stub() {
        return;
    }
    let mut child = spawn_stub("crash");
    let mut bridge = LspBridge::from_child(&mut child).expect("handshake");
    let err = bridge
        .definition("/w/src/main.rs", 1, 1)
        .expect_err("crash");
    assert_eq!(err, LspError::Unavailable);
    if let Some(mut child) = bridge.shutdown() {
        // 回收：wait 返回退出码即无僵尸。
        let status = child.wait().expect("reap");
        assert!(!status.success());
    }
}

fn t_wrong_response_id_is_ignored() {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // 集成测试豁免（GATES 测试口径）
    if maybe_run_stub() {
        return;
    }
    let mut child = spawn_stub("wrong-id");
    let mut bridge = LspBridge::from_child(&mut child).expect("handshake");
    let error = bridge
        .definition("/w/src/main.rs", 1, 1)
        .expect_err("response for another request must not satisfy this call");
    assert_eq!(error, LspError::Unavailable);
    if let Some(mut child) = bridge.shutdown() {
        let _ = child.wait();
    }
}

fn t_symbol_bridge_uses_named_symbol_position() {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // 集成测试豁免（GATES 测试口径）
    if maybe_run_stub() {
        return;
    }
    use std::os::unix::fs::PermissionsExt as _;

    let root = std::env::temp_dir().join(format!(
        "dilu-lsp-symbol-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    let source_dir = root.join("src");
    std::fs::create_dir_all(&source_dir).expect("source directory");
    std::fs::write(
        source_dir.join("main.rs"),
        "// needle appears before the source identifier\nfn main() {\n    let needle = 1;\n    needle\n}\n",
    )
    .expect("source file");

    let exe = std::env::current_exe().expect("test exe path");
    let quoted_exe = exe.to_string_lossy().replace('\'', "'\\''");
    let server = root.join("stub-server.sh");
    std::fs::write(
        &server,
        format!("#!/bin/sh\nexec '{quoted_exe}' --stub-mode symbol-position\n"),
    )
    .expect("stub script");
    let mut permissions = std::fs::metadata(&server)
        .expect("stub metadata")
        .permissions();
    permissions.set_mode(0o700);
    std::fs::set_permissions(&server, permissions).expect("stub executable");

    let bridge = LspSymbolBridge::connect(&server).expect("symbol stub handshake");
    let definition = bridge
        .find_definition(&root, Some(std::path::Path::new("src/main.rs")), "needle")
        .expect("definition query")
        .expect("definition hit");
    assert_eq!(definition.line, 3);
    assert_eq!(definition.column, 9);

    let references = bridge
        .find_references(&root, Some(std::path::Path::new("src/main.rs")), "needle")
        .expect("references query");
    assert_eq!(references.hits.len(), 1);
    assert_eq!(references.hits[0].line, 3);
    assert_eq!(references.hits[0].column, 9);

    drop(bridge);
    std::fs::remove_dir_all(root).expect("remove test directory");
}
