#![forbid(unsafe_code)]
//! 进程级网络出口代理（M2）：HTTP CONNECT，默认拒绝、按域名放行、
//! 放行后才解析 DNS、不依赖环境变量（ROADMAP M2 / egress-proxy spec）。
//! Linux 联动（ADR-0020）：UDS bridge 把 namespace relay 的 CONNECT 流
//! 转发给主进程代理；socket 位于 0700 私有目录。

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;

/// accept 循环的监听器缝：TcpListener 与 UnixListener 在 std 里没有共同
/// trait（accept 返回的流类型也彼此独立），泛型只能靠这个最小本地缝收敛。
/// 仅暴露本 crate 用到的两个操作；accept 丢弃 peer 地址（三处调用点原本
/// 就不使用）。
trait Accept {
    type Stream: AcceptedStream + Send + 'static;
    fn set_nonblocking(&self, nonblocking: bool) -> std::io::Result<()>;
    fn accept(&self) -> std::io::Result<Self::Stream>;
}

impl Accept for TcpListener {
    type Stream = TcpStream;
    fn set_nonblocking(&self, nonblocking: bool) -> std::io::Result<()> {
        TcpListener::set_nonblocking(self, nonblocking)
    }
    fn accept(&self) -> std::io::Result<TcpStream> {
        TcpListener::accept(self).map(|(stream, _)| stream)
    }
}

impl Accept for std::os::unix::net::UnixListener {
    type Stream = std::os::unix::net::UnixStream;
    fn set_nonblocking(&self, nonblocking: bool) -> std::io::Result<()> {
        std::os::unix::net::UnixListener::set_nonblocking(self, nonblocking)
    }
    fn accept(&self) -> std::io::Result<Self::Stream> {
        std::os::unix::net::UnixListener::accept(self).map(|(stream, _)| stream)
    }
}

/// 被接受流的缝：恢复阻塞模式。与 `Accept` 同理，两种流没有共同 trait。
trait AcceptedStream {
    fn set_nonblocking(&self, nonblocking: bool) -> std::io::Result<()>;
    fn try_clone(&self) -> std::io::Result<Self>
    where
        Self: Sized;
    fn shutdown(&self) -> std::io::Result<()>;
}

impl AcceptedStream for TcpStream {
    fn set_nonblocking(&self, nonblocking: bool) -> std::io::Result<()> {
        TcpStream::set_nonblocking(self, nonblocking)
    }
    fn try_clone(&self) -> std::io::Result<Self> {
        TcpStream::try_clone(self)
    }
    fn shutdown(&self) -> std::io::Result<()> {
        TcpStream::shutdown(self, std::net::Shutdown::Both)
    }
}

impl AcceptedStream for std::os::unix::net::UnixStream {
    fn set_nonblocking(&self, nonblocking: bool) -> std::io::Result<()> {
        std::os::unix::net::UnixStream::set_nonblocking(self, nonblocking)
    }
    fn try_clone(&self) -> std::io::Result<Self> {
        std::os::unix::net::UnixStream::try_clone(self)
    }
    fn shutdown(&self) -> std::io::Result<()> {
        std::os::unix::net::UnixStream::shutdown(self, std::net::Shutdown::Both)
    }
}

/// 共享 accept 轮询循环：200ms 非阻塞轮询感知停止信号；每条连接恢复阻塞
/// 模式后在独立线程里交给 `handler`。停止检查、WouldBlock 睡眠、致命错误
/// 退出、退出时恢复阻塞模式，均与原先的三份手写循环逐行为一致。
fn accept_loop<L, F>(listener: &L, stop: &std::sync::atomic::AtomicBool, handler: F)
where
    L: Accept,
    F: Fn(L::Stream) + Send + Sync + 'static,
{
    // 每条连接线程都要拿到 handler，Arc 克隆共享（原先各循环逐连接克隆
    // 捕获变量，语义等价）。
    let handler = std::sync::Arc::new(handler);
    let active = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut workers = Vec::new();
    let mut next_id = 0usize;
    loop {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        listener.set_nonblocking(true).ok();
        match listener.accept() {
            Ok(stream) => {
                // macOS/BSD 上 accept 返回的 socket 继承 listener 的非阻塞
                // 标志；pump 线程需要阻塞式读写，先恢复。
                stream.set_nonblocking(false).ok();
                let tracked_stream = match stream.try_clone() {
                    Ok(stream) => stream,
                    Err(_) => continue,
                };
                let id = next_id;
                next_id = next_id.wrapping_add(1);
                active
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(id, tracked_stream);
                let handler = std::sync::Arc::clone(&handler);
                let active_connections = std::sync::Arc::clone(&active);
                workers.push(std::thread::spawn(move || {
                    handler(stream);
                    active_connections
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .remove(&id);
                }));
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            Err(_) => break,
        }
        let mut index = 0;
        while index < workers.len() {
            if workers[index].is_finished() {
                let worker = workers.remove(index);
                let _ = worker.join();
            } else {
                index += 1;
            }
        }
    }
    listener.set_nonblocking(false).ok();
    for stream in active
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .values()
    {
        let _ = stream.shutdown();
    }
    for worker in workers {
        let _ = worker.join();
    }
}

/// 三类监听句柄（EgressProxy/SocketBridge/NamespaceRelay）共有的收尾语义：
/// 置停止信号并回收监听线程。这份两步模板原先在三个 stop() 与三个 Drop 里
/// 共 ×6 份逐字重复，收敛到这一个函数；Drop 的额外清理（bridge 的 socket/
/// 目录删除）与类型名绑定，语言要求逐类型 impl，留在各自块内。
fn stop_and_join(
    stop: &std::sync::atomic::AtomicBool,
    thread: &mut Option<std::thread::JoinHandle<()>>,
) {
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    if let Some(t) = thread.take() {
        let _ = t.join();
    }
}

/// 域名解析缝：真实实现走系统 resolver；测试注入以断言「拒绝路径零 DNS」。
pub trait Resolver: Send + Sync + 'static {
    fn resolve(&self, host: &str) -> std::io::Result<Vec<std::net::SocketAddr>>;
}

/// 系统 resolver。
pub struct SystemResolver;

impl Resolver for SystemResolver {
    fn resolve(&self, host: &str) -> std::io::Result<Vec<std::net::SocketAddr>> {
        (host, 0u16).to_socket_addrs().map(|it| it.collect())
    }
}

/// 放行项：精确域名 + 可选端口覆盖（缺省 443）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AllowEntry {
    pub host: String,
    pub port: u16,
}

/// 解析 `host` 或 `host:port`（大小写不敏感、去尾部点）。
pub fn parse_allow_entry(raw: &str) -> Option<AllowEntry> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let (host, port) = match raw.rsplit_once(':') {
        // IPv6 字面量不在放行清单支持范围（最小实现；记录于 design）。
        Some((host, port)) => (host, port.parse::<u16>().ok()?),
        None => (raw, 443),
    };
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || host.contains(':') || port == 0 || host.chars().any(char::is_whitespace) {
        return None;
    }
    Some(AllowEntry { host, port })
}

/// 放行清单：空清单 = 默认拒绝一切。
#[derive(Clone, Debug, Default)]
pub struct AllowList {
    entries: Vec<AllowEntry>,
}

impl AllowList {
    pub fn parse(raw: &str) -> Self {
        Self {
            entries: raw.split(',').filter_map(parse_allow_entry).collect(),
        }
    }

    /// 精确匹配（大小写不敏感）；端口必须一致。
    pub fn allows(&self, host: &str, port: u16) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.entries
            .iter()
            .any(|e| e.host == host && e.port == port)
    }
}

/// 代理句柄：本地监听端口 + 停止信号。
pub struct EgressProxy {
    pub port: u16,
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl EgressProxy {
    /// 启动代理：绑定 127.0.0.1 随机端口，内核分配避免固定端口冲突。
    pub fn spawn(allow: AllowList, resolver: Arc<dyn Resolver>) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_flag = stop.clone();
        let thread = std::thread::spawn(move || {
            accept_loop(&listener, &stop_flag, move |client: TcpStream| {
                // 评审 P2（慢速客户端耗线程）：读头阶段先给 10s
                // 读超时，超时即断；隧道阶段仍无超时（长连接语义）。
                client
                    .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                    .ok();
                handle_connect(client, &allow, resolver.as_ref());
            });
        });
        Ok(Self {
            port,
            stop,
            thread: Some(thread),
        })
    }

    /// 触发收尾：置停止信号并回收线程（语义见 `stop_and_join`）。
    pub fn stop(mut self) {
        stop_and_join(&self.stop, &mut self.thread);
    }
}

impl Drop for EgressProxy {
    fn drop(&mut self) {
        stop_and_join(&self.stop, &mut self.thread);
    }
}

/// UDS bridge 句柄（ADR-0020 / egress-proxy 2.7）：namespace relay 经此进入主进程代理。
pub struct SocketBridge {
    /// bridge socket 路径；目录权限 0700，仅当前用户可访问。
    pub socket_path: std::path::PathBuf,
    /// 私有目录句柄：持有以在 Drop 时递归清理（评审 P2：/tmp 目录泄漏）。
    directory_cleanup: Option<std::path::PathBuf>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SocketBridge {
    /// 启动 bridge：监听 UDS，接受到的每条连接视作一条 CONNECT 流，
    /// 全部交给与 EgressProxy 相同的裁决逻辑（allowlist → DNS → 上游隧道）。
    /// proxy_port 指向主进程 CONNECT 代理；bridge 不解析 DNS。
    pub fn spawn(proxy_port: u16, directory: &std::path::Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(directory)?;
        // 契约（egress-proxy 2.7）：socket 必须在 0700 私有目录里。
        // 不信任调用方传来的目录权限，这里强制收紧。
        set_permissions_mode(directory, 0o700)?;
        let socket_path = directory.join("egress.sock");
        let _ = std::fs::remove_file(&socket_path);
        let listener = std::os::unix::net::UnixListener::bind(&socket_path)?;
        // 0700 私有目录由调用方给定；文件本身限当前用户读写。
        set_socket_permissions(&socket_path)?;
        let loopback = ("127.0.0.1", proxy_port)
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| std::io::Error::other("egress proxy loopback address unavailable"))?;
        let upstream = TcpStream::connect_timeout(&loopback, std::time::Duration::from_secs(2))?;
        // upstream 仅用于验证代理在线；真实转发在每条连接线程里新建连接。
        drop(upstream);
        // 评审 P2：探活连接被代理 accept 后阻塞等一个永不到来的 CONNECT 头，
        // 每次启动泄漏一个挂死线程。代理侧已加读超时（见 accept 循环），
        // 此处无需额外处理，注释仅记录因果。
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_flag = stop.clone();
        let socket_in_thread = socket_path.clone();
        let thread = std::thread::spawn(move || {
            accept_loop(
                &listener,
                &stop_flag,
                move |relay: std::os::unix::net::UnixStream| {
                    if let Ok(proxy) = TcpStream::connect(("127.0.0.1", proxy_port)) {
                        pump_streams(relay, proxy);
                    }
                },
            );
            let _ = std::fs::remove_file(&socket_in_thread);
        });
        Ok(Self {
            socket_path,
            // 仅当目录是我们创建的私有目录（含固定名 socket 文件）才随 Drop
            // 递归清理；调用方自建目录时不接管其所有权。
            directory_cleanup: directory
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("dilu-egress-"))
                .then(|| directory.to_path_buf()),
            stop,
            thread: Some(thread),
        })
    }

    pub fn stop(mut self) {
        stop_and_join(&self.stop, &mut self.thread);
    }
}

impl Drop for SocketBridge {
    fn drop(&mut self) {
        stop_and_join(&self.stop, &mut self.thread);
        // socket 与目录清理是 bridge 独有语义，无法并入共享收尾。
        let _ = std::fs::remove_file(&self.socket_path);
        if let Some(dir) = self.directory_cleanup.take() {
            let _ = std::fs::remove_dir(&dir);
        }
    }
}

fn set_socket_permissions(path: &std::path::Path) -> std::io::Result<()> {
    set_permissions_mode(path, 0o600)
}

/// Namespace relay 句柄（ADR-0020 决策 4）：namespace 内监听固定 loopback 端口，
/// 每条 TCP 连接的字节原样经 UDS 转给主进程侧 bridge；relay 不解析 DNS、
/// 不碰 allowlist（裁决仍在主进程代理）。bridge 不在时立即关闭连接。
pub struct NamespaceRelay {
    pub port: u16,
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl NamespaceRelay {
    /// bind_addr 固定为 namespace 内 loopback（由调用方传入 127.0.0.1）。
    pub fn spawn(
        bind_addr: std::net::IpAddr,
        bridge_socket: &std::path::Path,
    ) -> std::io::Result<Self> {
        Self::spawn_fixed(bind_addr, 0, bridge_socket)
    }

    /// 固定端口变体（ADR-0020）：namespace 内 Landlock/seccomp 需要父进程预先
    /// 选定端口；port 0 退化为随机端口（测试与主进程侧沿用）。
    pub fn spawn_fixed(
        bind_addr: std::net::IpAddr,
        port: u16,
        bridge_socket: &std::path::Path,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind((bind_addr, port))?;
        let port = listener.local_addr()?.port();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_flag = stop.clone();
        let bridge_socket = bridge_socket.to_path_buf();
        let thread = std::thread::spawn(move || {
            accept_loop(&listener, &stop_flag, move |client: TcpStream| {
                let bridge_socket = bridge_socket.clone();
                std::thread::spawn(move || {
                    match std::os::unix::net::UnixStream::connect(&bridge_socket) {
                        Ok(bridge) => pump_tcp_to_uds(client, bridge),
                        Err(_) => drop(client), // bridge 不在：立即关闭
                    }
                });
            });
        });
        Ok(Self {
            port,
            stop,
            thread: Some(thread),
        })
    }

    pub fn stop(mut self) {
        stop_and_join(&self.stop, &mut self.thread);
    }
}

impl Drop for NamespaceRelay {
    fn drop(&mut self) {
        stop_and_join(&self.stop, &mut self.thread);
    }
}

fn set_permissions_mode(path: &std::path::Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// 双向搬运任意读写流（relay 的 TCP↔UDS 与 bridge 的 UDS↔TCP 同构）。
/// try_clone/shutdown 都是 socket 专属：std 无 Socket trait，只能宏。
macro_rules! pump_sockets {
    ($a:expr, $b:expr) => {{
        let mut a = $a;
        let mut b = $b;
        let mut b2 = match b.try_clone() {
            Ok(s) => s,
            Err(_) => return,
        };
        let mut a2 = match a.try_clone() {
            Ok(s) => s,
            Err(_) => return,
        };
        let up = std::thread::spawn(move || {
            let _ = std::io::copy(&mut a2, &mut b2);
            let _ = b2.shutdown(std::net::Shutdown::Write);
        });
        let _ = std::io::copy(&mut b, &mut a);
        let _ = a.shutdown(std::net::Shutdown::Write);
        let _ = up.join();
    }};
}

/// 双向搬运 Unix/TCP 流直到任一侧关闭。
fn pump_streams(a: std::os::unix::net::UnixStream, b: TcpStream) {
    pump_sockets!(a, b);
}

/// 双向搬运 TCP↔UDS（namespace relay → bridge）。
fn pump_tcp_to_uds(tcp: TcpStream, uds: std::os::unix::net::UnixStream) {
    pump_sockets!(tcp, uds);
}

/// 处理一条 CONNECT：读请求头 → 放行判定（不通过零 DNS）→ 解析 → 连接 → 双向转发。
fn handle_connect(mut client: TcpStream, allow: &AllowList, resolver: &dyn Resolver) {
    let request = match read_connect_request(&mut client) {
        Some(r) => r,
        None => return,
    };
    if !allow.allows(&request.host, request.port) {
        // 默认拒绝；拒绝路径零 DNS（spec：放行后才解析 DNS）。
        let _ = client.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
        return;
    }
    let mut target = match resolver.resolve(&request.host) {
        Ok(addrs) => match addrs.into_iter().next() {
            Some(addr) => addr,
            None => {
                let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n");
                return;
            }
        },
        Err(_) => {
            let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n");
            return;
        }
    };
    target.set_port(request.port);
    let upstream = match TcpStream::connect_timeout(&target, std::time::Duration::from_secs(10)) {
        Ok(s) => s,
        Err(_) => {
            let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n");
            return;
        }
    };
    let _ = client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n");
    tunnel(client, upstream);
}

struct ConnectRequest {
    host: String,
    port: u16,
}

/// 读 CONNECT 请求行 + 头（到空行为止），返回 host:port。
fn read_connect_request(stream: &mut TcpStream) -> Option<ConnectRequest> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if buf.len() > 16 * 1024 {
            return None;
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let line = text.lines().next()?;
    // 形如 CONNECT host:port HTTP/1.1
    let mut parts = line.split_whitespace();
    let method = parts.next()?;
    if !method.eq_ignore_ascii_case("CONNECT") {
        return None;
    }
    let authority = parts.next()?;
    let (host, port) = authority.rsplit_once(':')?;
    let port = port.parse().ok()?;
    Some(ConnectRequest {
        host: host.to_owned(),
        port,
    })
}

/// 隧道：双向搬运直到任一侧关闭。与 `pump_sockets!` 同构（Tcp↔Tcp 也是
/// socket 对），直接复用宏，不再保留第二份拷贝。
fn tunnel(a: TcpStream, b: TcpStream) {
    pump_sockets!(a, b);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct CountingResolver {
        count: AtomicUsize,
        answers: std::sync::Mutex<std::collections::HashMap<String, Vec<std::net::SocketAddr>>>,
    }

    impl CountingResolver {
        fn new(entries: &[(&str, &str)]) -> Self {
            let mut answers = std::collections::HashMap::new();
            for (host, ip) in entries {
                let addr = std::net::SocketAddr::new(ip.parse().unwrap(), 0);
                answers.insert((*host).to_owned(), vec![addr]);
            }
            Self {
                count: AtomicUsize::new(0),
                answers: std::sync::Mutex::new(answers),
            }
        }
    }

    impl Resolver for CountingResolver {
        fn resolve(&self, host: &str) -> std::io::Result<Vec<std::net::SocketAddr>> {
            self.count
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.answers
                .lock()
                .unwrap()
                .get(host)
                .cloned()
                .ok_or_else(|| std::io::Error::other("no answer"))
        }
    }

    fn connect_via(proxy: &EgressProxy, authority: &str) -> std::io::Result<TcpStream> {
        let mut client = TcpStream::connect(("127.0.0.1", proxy.port))?;
        let request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n");
        client.write_all(request.as_bytes())?;
        let mut response = vec![0u8; 128];
        let n = client.read(&mut response)?;
        let text = String::from_utf8_lossy(&response[..n]).into_owned();
        if text.starts_with("HTTP/1.1 200") {
            Ok(client)
        } else {
            Err(std::io::Error::other(format!("refused: {text}")))
        }
    }

    #[test]
    fn empty_allowlist_denies_everything_with_zero_dns() {
        let resolver = Arc::new(CountingResolver::new(&[("any.host", "127.0.0.1")]));
        let proxy = EgressProxy::spawn(AllowList::default(), resolver.clone()).unwrap();
        let error = connect_via(&proxy, "any.host:443").expect_err("empty allowlist must deny");
        assert!(error.to_string().contains("403"), "got: {error}");
        assert_eq!(resolver.count.load(std::sync::atomic::Ordering::Relaxed), 0);
        proxy.stop();
    }

    #[test]
    fn denied_host_produces_zero_dns_queries() {
        let resolver = Arc::new(CountingResolver::new(&[("api.example.com", "127.0.0.1")]));
        let proxy =
            EgressProxy::spawn(AllowList::parse("api.example.com"), resolver.clone()).unwrap();
        let error = connect_via(&proxy, "evil.com:443").expect_err("unlisted host must deny");
        assert!(error.to_string().contains("403"), "got: {error}");
        assert_eq!(resolver.count.load(std::sync::atomic::Ordering::Relaxed), 0);
        proxy.stop();
    }

    #[test]
    fn allowed_host_tunnels_after_dns() {
        // 回声上游：验证隧道真的建起来且字节双向可通。
        let upstream = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = upstream.accept() {
                let mut echo = [0u8; 16];
                if let Ok(n) = std::io::Read::read(&mut s, &mut echo) {
                    let _ = s.write_all(&echo[..n]);
                }
            }
        });
        let resolver = Arc::new(CountingResolver::new(&[("api.example.com", "127.0.0.1")]));
        let proxy = EgressProxy::spawn(
            AllowList::parse(&format!("api.example.com:{upstream_port}")),
            resolver.clone(),
        )
        .unwrap();
        let mut client = connect_via(&proxy, &format!("api.example.com:{upstream_port}"))
            .expect("allowed host must tunnel");
        assert_eq!(
            resolver.count.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "DNS exactly once, after allow"
        );
        // 隧道建立是异步的（代理线程回 200 后才起 pump）；等待后写避免把
        // ping 写进尚未建立的管道（真客户端也会等 TLS 握手响应，这里等价）。
        std::thread::sleep(std::time::Duration::from_millis(150));
        client.write_all(b"ping").unwrap();
        let mut echo = [0u8; 4];
        client.read_exact(&mut echo).unwrap();
        assert_eq!(&echo, b"ping");
        proxy.stop();
    }

    #[test]
    fn stopping_proxy_closes_and_joins_active_tunnels() {
        let upstream = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let upstream_thread = std::thread::spawn(move || {
            let (mut stream, _) = upstream.accept().unwrap();
            let mut byte = [0u8; 1];
            let _ = stream.read(&mut byte);
        });
        let resolver = Arc::new(CountingResolver::new(&[("api.example.com", "127.0.0.1")]));
        let proxy = EgressProxy::spawn(
            AllowList::parse(&format!("api.example.com:{upstream_port}")),
            resolver,
        )
        .unwrap();
        let mut client = connect_via(&proxy, &format!("api.example.com:{upstream_port}"))
            .expect("allowed host must tunnel");

        proxy.stop();

        client
            .set_read_timeout(Some(std::time::Duration::from_secs(1)))
            .unwrap();
        let mut byte = [0u8; 1];
        assert_eq!(client.read(&mut byte).unwrap(), 0);
        upstream_thread.join().unwrap();
    }

    #[test]
    fn port_must_match_allow_entry() {
        let resolver = Arc::new(CountingResolver::new(&[("api.example.com", "127.0.0.1")]));
        let proxy =
            EgressProxy::spawn(AllowList::parse("api.example.com:8443"), resolver.clone()).unwrap();
        let error =
            connect_via(&proxy, "api.example.com:443").expect_err("port mismatch must deny");
        assert!(error.to_string().contains("403"), "got: {error}");
        assert_eq!(resolver.count.load(std::sync::atomic::Ordering::Relaxed), 0);
        proxy.stop();
    }

    #[test]
    fn allow_entry_parsing_normalizes_case_and_trailing_dot() {
        assert_eq!(
            parse_allow_entry("API.Example.COM."),
            Some(AllowEntry {
                host: "api.example.com".to_owned(),
                port: 443
            })
        );
        assert_eq!(
            parse_allow_entry("host:8443"),
            Some(AllowEntry {
                host: "host".to_owned(),
                port: 8443
            })
        );
        assert_eq!(
            parse_allow_entry("API.Example.COM.:8443"),
            Some(AllowEntry {
                host: "api.example.com".to_owned(),
                port: 8443
            })
        );
        assert_eq!(parse_allow_entry("host:invalid"), None);
        assert_eq!(parse_allow_entry("host:0"), None);
        assert_eq!(parse_allow_entry("   "), None);
    }

    #[test]
    fn https_proxy_env_has_no_effect() {
        // 配置口径：代理行为只由 AllowList 决定；实现不读任何 PROXY 环境变量
        // （grep 可证：lib.rs 无 env::var）。行为断言与 empty_allowlist 用例同构。
        let resolver = Arc::new(CountingResolver::new(&[]));
        let proxy = EgressProxy::spawn(AllowList::default(), resolver.clone()).unwrap();
        let error = connect_via(&proxy, "any.host:443").expect_err("deny");
        assert!(error.to_string().contains("403"));
        proxy.stop();
    }

    /// UDS bridge（egress-proxy 2.7）：relay 经 Unix socket 进主进程代理，
    /// 双向字节可达；拒绝路径仍零 DNS。
    #[test]
    fn bridge_tunnels_connect_bidirectionally() {
        let directory = tempfile::tempdir().unwrap();
        let upstream = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = upstream.accept() {
                let mut echo = [0u8; 16];
                if let Ok(n) = std::io::Read::read(&mut s, &mut echo) {
                    let _ = s.write_all(&echo[..n]);
                }
            }
        });
        let resolver = Arc::new(CountingResolver::new(&[("api.example.com", "127.0.0.1")]));
        let proxy = EgressProxy::spawn(
            AllowList::parse(&format!("api.example.com:{upstream_port}")),
            resolver.clone(),
        )
        .unwrap();
        let bridge = SocketBridge::spawn(proxy.port, directory.path()).unwrap();
        let mut relay = std::os::unix::net::UnixStream::connect(&bridge.socket_path).unwrap();
        let authority = format!("api.example.com:{upstream_port}");
        let request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n");
        relay.write_all(request.as_bytes()).unwrap();
        let mut response = vec![0u8; 128];
        let n = relay.read(&mut response).unwrap();
        assert!(String::from_utf8_lossy(&response[..n]).starts_with("HTTP/1.1 200"));
        assert_eq!(resolver.count.load(std::sync::atomic::Ordering::Relaxed), 1);
        std::thread::sleep(std::time::Duration::from_millis(150));
        relay.write_all(b"ping").unwrap();
        let mut echo = [0u8; 4];
        relay.read_exact(&mut echo).unwrap();
        assert_eq!(&echo, b"ping");
        bridge.stop();
        proxy.stop();
    }

    #[test]
    fn bridge_denied_target_returns_403_with_zero_dns() {
        let directory = tempfile::tempdir().unwrap();
        let resolver = Arc::new(CountingResolver::new(&[("api.example.com", "127.0.0.1")]));
        let proxy =
            EgressProxy::spawn(AllowList::parse("api.example.com"), resolver.clone()).unwrap();
        let bridge = SocketBridge::spawn(proxy.port, directory.path()).unwrap();
        let mut relay = std::os::unix::net::UnixStream::connect(&bridge.socket_path).unwrap();
        relay
            .write_all(b"CONNECT evil.com:443 HTTP/1.1\r\nHost: evil.com:443\r\n\r\n")
            .unwrap();
        let mut response = vec![0u8; 128];
        let n = relay.read(&mut response).unwrap();
        assert!(String::from_utf8_lossy(&response[..n]).starts_with("HTTP/1.1 403"));
        assert_eq!(resolver.count.load(std::sync::atomic::Ordering::Relaxed), 0);
        bridge.stop();
        proxy.stop();
    }

    /// 安全默认：bridge 必须把 socket 目录收窄到 0700，socket 文件 0600。
    #[test]
    fn bridge_socket_directory_is_private_to_current_user() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let proxy = EgressProxy::spawn(
            AllowList::parse("api.example.com"),
            Arc::new(CountingResolver::new(&[])),
        )
        .unwrap();
        let bridge = SocketBridge::spawn(proxy.port, directory.path()).unwrap();
        let dir_mode = std::fs::metadata(directory.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(dir_mode & 0o777, 0o700, "bridge directory must be 0700");
        let sock_mode = std::fs::metadata(&bridge.socket_path)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(sock_mode & 0o777, 0o600, "socket file must be 0600");
        bridge.stop();
        proxy.stop();
    }

    /// 停止后 socket 文件清理，新连接失败。
    #[test]
    fn bridge_stop_removes_socket_and_refuses_new_connections() {
        let directory = tempfile::tempdir().unwrap();
        let proxy =
            EgressProxy::spawn(AllowList::default(), Arc::new(CountingResolver::new(&[]))).unwrap();
        let bridge = SocketBridge::spawn(proxy.port, directory.path()).unwrap();
        let socket_path = bridge.socket_path.clone();
        bridge.stop();
        assert!(!socket_path.exists(), "stop must remove the socket file");
        assert!(
            std::os::unix::net::UnixStream::connect(&socket_path).is_err(),
            "stopped bridge must refuse connections"
        );
        proxy.stop();
    }

    /// Namespace relay（egress-proxy 2.8）：TCP 进 → UDS 出（bridge），双向无损；
    /// bridge 不在时连接被立刻关闭（fail closed，不挂死）。
    #[test]
    fn relay_tunnels_tcp_over_uds_bidirectionally() {
        let directory = tempfile::tempdir().unwrap();
        let upstream = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = upstream.accept() {
                let mut echo = [0u8; 16];
                if let Ok(n) = std::io::Read::read(&mut s, &mut echo) {
                    let _ = s.write_all(&echo[..n]);
                }
            }
        });
        let resolver = Arc::new(CountingResolver::new(&[("api.example.com", "127.0.0.1")]));
        let proxy = EgressProxy::spawn(
            AllowList::parse(&format!("api.example.com:{upstream_port}")),
            resolver.clone(),
        )
        .unwrap();
        let bridge = SocketBridge::spawn(proxy.port, directory.path()).unwrap();
        let relay = NamespaceRelay::spawn(
            "127.0.0.1".parse::<std::net::Ipv4Addr>().unwrap().into(),
            &bridge.socket_path,
        )
        .unwrap();
        let mut via_relay = TcpStream::connect(("127.0.0.1", relay.port)).unwrap();
        let authority = format!("api.example.com:{upstream_port}");
        let request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n");
        via_relay.write_all(request.as_bytes()).unwrap();
        let mut response = vec![0u8; 128];
        let n = via_relay.read(&mut response).unwrap();
        assert!(String::from_utf8_lossy(&response[..n]).starts_with("HTTP/1.1 200"));
        via_relay.write_all(b"ping").unwrap();
        let mut echo = [0u8; 4];
        via_relay.read_exact(&mut echo).unwrap();
        assert_eq!(&echo, b"ping");
        relay.stop();
        bridge.stop();
        proxy.stop();
    }

    #[test]
    fn relay_closes_connections_when_bridge_socket_is_missing() {
        let directory = tempfile::tempdir().unwrap();
        let relay = NamespaceRelay::spawn(
            "127.0.0.1".parse::<std::net::Ipv4Addr>().unwrap().into(),
            &directory.path().join("missing.sock"),
        )
        .unwrap();
        let mut client = TcpStream::connect(("127.0.0.1", relay.port)).unwrap();
        client
            .write_all(b"CONNECT x:443 HTTP/1.1\r\nHost: x:443\r\n\r\n")
            .unwrap();
        // bridge 缺失：relay 必须关闭连接（读到 EOF），而非无限等待。
        let mut buf = [0u8; 16];
        assert_eq!(client.read(&mut buf).unwrap_or(0), 0, "expect EOF");
        relay.stop();
    }
}
