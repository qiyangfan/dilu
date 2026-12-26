//! 沙箱目标探针（仅测试编译）：由 helper exec 进沙箱，用退出码报告探测
//! 结果，供 Linux 真机端到端用例断言沙箱边界（tasks 1.2/1.4/1.5）。
//! 退出码：0 = 探测成立；1 = 探测不成立；2 = 用法或内部错误。

use std::io::{Read as _, Write as _};
use std::net::{TcpStream, ToSocketAddrs as _};
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        // cargo test 会把本载体当 harness=false 的测试目标空跑一次：
        // 直接成功退出，避免被计为失败（与 helper-carrier 同约定）。
        return;
    }
    std::process::exit(run(&args));
}

fn run(args: &[String]) -> i32 {
    let cmd = args.first().map(String::as_str);
    let arg1 = args.get(1).map(String::as_str);
    let arg2 = args.get(2).map(String::as_str);
    match (cmd, arg1, arg2) {
        (Some("write"), Some(path), _) => probe_write(path),
        (Some("read"), Some(path), _) => probe_read(path),
        (Some("connect"), Some(authority), None) => probe_connect(authority),
        (Some("proxy-connect"), Some(port), Some(authority)) => {
            probe_proxy_connect(port, authority)
        }
        #[cfg(target_os = "linux")]
        (Some("io-uring"), None, None) => probe_io_uring(),
        #[cfg(target_os = "linux")]
        (Some("vsock"), None, None) => probe_vsock(),
        _ => {
            eprintln!(
                "usage: sandbox-probe write|read <path> | connect <ip:port> | proxy-connect <port> <host:port> | io-uring | vsock"
            );
            2
        }
    }
}

fn probe_write(path: &str) -> i32 {
    match std::fs::write(path, b"probe") {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

fn probe_read(path: &str) -> i32 {
    match std::fs::read(path) {
        Ok(_) => 0,
        Err(_) => 1,
    }
}

/// 直连探测：参数必须是 IP 字面量（不触发 DNS），成功 = 0，失败 = 1。
fn probe_connect(authority: &str) -> i32 {
    let addr = match authority.to_socket_addrs().ok().and_then(|mut a| a.next()) {
        Some(addr) => addr,
        None => return 2,
    };
    match TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
        Ok(_) => 0,
        Err(_) => 1,
    }
}

/// 经 namespace 内 relay 说 HTTP CONNECT（与 egress-proxy 的 connect_via 同协议）。
fn probe_proxy_connect(port: &str, authority: &str) -> i32 {
    let port: u16 = match port.parse() {
        Ok(port) => port,
        Err(_) => return 2,
    };
    let mut stream = match TcpStream::connect(("127.0.0.1", port)) {
        Ok(stream) => stream,
        Err(_) => return 1,
    };
    let request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() {
        return 1;
    }
    let mut response = vec![0u8; 128];
    match stream.read(&mut response) {
        Ok(n) if response[..n].starts_with(b"HTTP/1.1 200") => 0,
        _ => 1,
    }
}

/// io_uring_setup(2) 按 syscall 号探测（与 linux.rs 过滤器的拒绝同号）；
/// 封锁生效 = EPERM = 1。
#[cfg(target_os = "linux")]
fn probe_io_uring() -> i32 {
    // SAFETY: 纯 syscall 探测，entries=1、params=NULL，返回 fd 或 -1。
    let rc = unsafe { libc::syscall(425, 1usize, std::ptr::null_mut::<std::ffi::c_void>()) };
    if rc >= 0 {
        // SAFETY: rc 为 setup 成功返回的 fd。
        unsafe { libc::close(rc as std::ffi::c_int) };
        0
    } else {
        1
    }
}

/// AF_VSOCK=40 socket 探测（过滤器仅放行 AF_UNIX/AF_INET/AF_INET6）；
/// 封锁生效 = EPERM = 1。
#[cfg(target_os = "linux")]
fn probe_vsock() -> i32 {
    // SAFETY: 纯 socket() 探测，返回 fd 或 -1。
    let fd = unsafe { libc::socket(40, libc::SOCK_STREAM, 0) };
    if fd >= 0 {
        // SAFETY: fd 为新建 socket。
        unsafe { libc::close(fd) };
        0
    } else {
        1
    }
}
