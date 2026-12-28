//! Linux helper（ADR-0020）：同一 Dilu 可执行文件的隐藏模式。
//!
//! 父进程 spawn 自身后传「helper 请求」（stdin），helper 在子进程中依次：
//! user namespace → UID/GID 映射 → mount namespace（private）→ `.git` 递归只读
//! bind mount → network namespace（断网 / egress relay）→ Landlock/seccomp →
//! 收 capabilities → exec 目标命令。任何一步失败都 exit 非零，目标不执行。
//!
//! egress 时 helper 先 fork 出 relay 子进程（namespace 内固定端口 → UDS bridge
//! → 主进程代理），PDEATHSIG 保证 relay 只活到目标进程退出。
//!
//! 本模块的「可单测」部分（请求编解码、argv/路径原始字节保真、协议上限）
//! 跨平台编译；syscall 部分仅 Linux。unsafe 集中于 `sys` 子模块，逐块 SAFETY。

/// helper 请求协议版本；不兼容时 helper 直接拒绝（宪法 Article 4 精神）。
pub const HELPER_PROTOCOL_VERSION: u32 = 1;

/// 请求总字节上限：路径和 argv 都不可能合理超过它（design D2「字节上限」）。
pub const HELPER_REQUEST_MAX_BYTES: usize = 64 * 1024;

/// helper 分发参数（main.rs 隐藏模式）：`dilu --dilu-sandbox-helper`。
pub const HELPER_ARG: &str = "--dilu-sandbox-helper";

/// readiness 握手 fd：父进程经此确认 namespace/挂载已就绪（design D2）。
/// launcher 在 pre_exec 里把 pipe 写端 dup2 到这里；exec 时 O_CLOEXEC 自动关闭。
#[cfg(target_os = "linux")]
pub(crate) const HELPER_READY_FD: i32 = 100;

/// exec 信号管道写端在 helper 进程内的固定 fd（父侧 dup2 注入）；exec 成功
/// = 内核 O_CLOEXEC 自动关它（父读到 EOF），失败 = helper 写错误字节。
#[cfg(target_os = "linux")]
pub(crate) const HELPER_EXEC_FD: i32 = 101;

/// helper 请求：全部字段原始字节，不做 UTF-8 有损转换。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperRequest {
    pub version: u32,
    /// namespace 内 relay 的固定 loopback 端口；0 = 无 egress（断网）。
    pub relay_port: u16,
    /// 主进程侧 bridge socket 路径（原始字节）；relay_port 为 0 时忽略。
    pub bridge_socket: Vec<u8>,
    /// workspace 真实路径（原始字节）。
    pub workspace: Vec<u8>,
    /// 只读挂载目标：`.git` 或 worktree 元数据目录（原始字节）；空 = 无挂载。
    pub git_metadata: Vec<u8>,
    /// 目标命令 argv（每段原始字节）。
    pub target_argv: Vec<Vec<u8>>,
}

impl HelperRequest {
    /// 编码：`version(u32 LE) | relay_port(u16 LE) | 段数(u32 LE) | 每段(u32 LE 长度 + 字节)`。
    /// 段顺序固定：bridge_socket、workspace、git_metadata、argv…。
    pub fn encode(&self) -> Result<Vec<u8>, HelperProtocolError> {
        if self.version != HELPER_PROTOCOL_VERSION {
            return Err(HelperProtocolError::Version(self.version));
        }
        if self.target_argv.is_empty() {
            return Err(HelperProtocolError::EmptyArgv);
        }
        let mut out = Vec::with_capacity(64);
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.relay_port.to_le_bytes());
        let segments = std::iter::once(&self.bridge_socket)
            .chain(std::iter::once(&self.workspace))
            .chain(std::iter::once(&self.git_metadata))
            .chain(self.target_argv.iter());
        let count: u32 = 3 + self.target_argv.len() as u32;
        out.extend_from_slice(&count.to_le_bytes());
        for segment in segments {
            let len = u32::try_from(segment.len()).map_err(|_| HelperProtocolError::TooLarge)?;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(segment);
        }
        if out.len() > HELPER_REQUEST_MAX_BYTES {
            return Err(HelperProtocolError::TooLarge);
        }
        Ok(out)
    }

    /// 解码；任何越界、截断、超限都拒绝（fail closed）。
    pub fn decode(bytes: &[u8]) -> Result<Self, HelperProtocolError> {
        if bytes.len() > HELPER_REQUEST_MAX_BYTES {
            return Err(HelperProtocolError::TooLarge);
        }
        let mut cursor = 0usize;
        fn take<const N: usize>(
            bytes: &[u8],
            cursor: &mut usize,
        ) -> Result<[u8; N], HelperProtocolError> {
            let end = cursor
                .checked_add(N)
                .ok_or(HelperProtocolError::Truncated)?;
            let slice = bytes
                .get(*cursor..end)
                .ok_or(HelperProtocolError::Truncated)?;
            *cursor = end;
            slice.try_into().map_err(|_| HelperProtocolError::Truncated)
        }
        let version = u32::from_le_bytes(take::<4>(bytes, &mut cursor)?);
        if version != HELPER_PROTOCOL_VERSION {
            return Err(HelperProtocolError::Version(version));
        }
        let relay_port = u16::from_le_bytes(take::<2>(bytes, &mut cursor)?);
        let count = u32::from_le_bytes(take::<4>(bytes, &mut cursor)?) as usize;
        if count < 3 {
            return Err(HelperProtocolError::Truncated);
        }
        let mut segments = Vec::with_capacity(count.min(1024));
        for _ in 0..count {
            let len = u32::from_le_bytes(take::<4>(bytes, &mut cursor)?) as usize;
            let end = cursor
                .checked_add(len)
                .ok_or(HelperProtocolError::Truncated)?;
            let segment = bytes
                .get(cursor..end)
                .ok_or(HelperProtocolError::Truncated)?
                .to_vec();
            cursor = end;
            segments.push(segment);
        }
        if cursor != bytes.len() {
            return Err(HelperProtocolError::Trailing(cursor, bytes.len()));
        }
        let mut segments = segments.into_iter();
        let bridge_socket = segments.next().ok_or(HelperProtocolError::Truncated)?;
        let workspace = segments.next().ok_or(HelperProtocolError::Truncated)?;
        let git_metadata = segments.next().ok_or(HelperProtocolError::Truncated)?;
        let target_argv: Vec<Vec<u8>> = segments.collect();
        if target_argv.is_empty() {
            return Err(HelperProtocolError::EmptyArgv);
        }
        Ok(Self {
            version,
            relay_port,
            bridge_socket,
            workspace,
            git_metadata,
            target_argv,
        })
    }
}

#[cfg(target_os = "linux")]
const HELPER_LAUNCH_PROTOCOL_VERSION: u32 = 2;

/// helper 启动策略的内部传输层。公开的 v1 `HelperRequest` 保持原样，
/// v2 仅增加调用方已经选定的网络开关和只读根。
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg(target_os = "linux")]
pub(crate) struct HelperLaunchRequest {
    pub(crate) request: HelperRequest,
    pub(crate) network_enabled: bool,
    /// `None` 仅用于兼容旧 v1 请求；`Some([])` 是调用方明确传入空列表。
    pub(crate) readonly_roots: Option<Vec<Vec<u8>>>,
}

#[cfg(target_os = "linux")]
impl HelperLaunchRequest {
    pub(crate) fn new(
        request: HelperRequest,
        network_enabled: bool,
        readonly_roots: Vec<Vec<u8>>,
    ) -> Self {
        Self {
            request,
            network_enabled,
            readonly_roots: Some(readonly_roots),
        }
    }

    pub(crate) fn encode(&self) -> Result<Vec<u8>, HelperProtocolError> {
        let request = self.request.encode()?;
        let roots = self.readonly_roots.as_deref().unwrap_or_default();
        let root_count = u32::try_from(roots.len()).map_err(|_| HelperProtocolError::TooLarge)?;
        let request_len =
            u32::try_from(request.len()).map_err(|_| HelperProtocolError::TooLarge)?;
        let mut out = Vec::with_capacity(13 + request.len());
        out.extend_from_slice(&HELPER_LAUNCH_PROTOCOL_VERSION.to_le_bytes());
        out.push(u8::from(self.network_enabled));
        out.extend_from_slice(&root_count.to_le_bytes());
        out.extend_from_slice(&request_len.to_le_bytes());
        out.extend_from_slice(&request);
        for root in roots {
            let len = u32::try_from(root.len()).map_err(|_| HelperProtocolError::TooLarge)?;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(root);
        }
        if out.len() > HELPER_REQUEST_MAX_BYTES {
            return Err(HelperProtocolError::TooLarge);
        }
        Ok(out)
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, HelperProtocolError> {
        if bytes.len() > HELPER_REQUEST_MAX_BYTES {
            return Err(HelperProtocolError::TooLarge);
        }
        let version = bytes
            .get(..4)
            .ok_or(HelperProtocolError::Truncated)?
            .try_into()
            .map(u32::from_le_bytes)
            .map_err(|_| HelperProtocolError::Truncated)?;
        match version {
            HELPER_PROTOCOL_VERSION => {
                return Ok(Self {
                    request: HelperRequest::decode(bytes)?,
                    network_enabled: false,
                    readonly_roots: None,
                });
            }
            HELPER_LAUNCH_PROTOCOL_VERSION => {}
            other => return Err(HelperProtocolError::Version(other)),
        }

        let mut cursor = 4usize;
        fn take<const N: usize>(
            bytes: &[u8],
            cursor: &mut usize,
        ) -> Result<[u8; N], HelperProtocolError> {
            let end = cursor
                .checked_add(N)
                .ok_or(HelperProtocolError::Truncated)?;
            let slice = bytes
                .get(*cursor..end)
                .ok_or(HelperProtocolError::Truncated)?;
            *cursor = end;
            slice.try_into().map_err(|_| HelperProtocolError::Truncated)
        }

        let network_enabled = match take::<1>(bytes, &mut cursor)?[0] {
            0 => false,
            1 => true,
            _ => return Err(HelperProtocolError::Truncated),
        };
        let root_count = u32::from_le_bytes(take::<4>(bytes, &mut cursor)?) as usize;
        let request_len = u32::from_le_bytes(take::<4>(bytes, &mut cursor)?) as usize;
        let request_end = cursor
            .checked_add(request_len)
            .ok_or(HelperProtocolError::Truncated)?;
        let request = HelperRequest::decode(
            bytes
                .get(cursor..request_end)
                .ok_or(HelperProtocolError::Truncated)?,
        )?;
        cursor = request_end;
        let mut roots = Vec::with_capacity(root_count.min(1024));
        for _ in 0..root_count {
            let len = u32::from_le_bytes(take::<4>(bytes, &mut cursor)?) as usize;
            let end = cursor
                .checked_add(len)
                .ok_or(HelperProtocolError::Truncated)?;
            roots.push(
                bytes
                    .get(cursor..end)
                    .ok_or(HelperProtocolError::Truncated)?
                    .to_vec(),
            );
            cursor = end;
        }
        if cursor != bytes.len() {
            return Err(HelperProtocolError::Trailing(cursor, bytes.len()));
        }
        Ok(Self {
            request,
            network_enabled,
            readonly_roots: Some(roots),
        })
    }
}

/// 协议错误：编码侧和解码侧共用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperProtocolError {
    Version(u32),
    EmptyArgv,
    TooLarge,
    Truncated,
    Trailing(usize, usize),
}

impl std::fmt::Display for HelperProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Version(v) => write!(f, "helper protocol version mismatch: {v}"),
            Self::EmptyArgv => write!(f, "helper request has empty target argv"),
            Self::TooLarge => write!(f, "helper request exceeds size cap"),
            Self::Truncated => write!(f, "helper request truncated"),
            Self::Trailing(pos, total) => {
                write!(f, "helper request has {total} bytes, {pos} consumed")
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub mod sys {
    //! Linux syscall FFI。每块 unsafe 附 SAFETY：参数、进程边界、失败路径。

    /// `unshare(2)`：按标志拆离 namespace。失败返回 errno。
    ///
    /// SAFETY: `unshare` 是 async-signal-safe 的纯内核调用；调用点在单线程
    /// helper 进程内，拆离后立即串行执行后续步骤，无并发共享状态。
    pub fn unshare(flags: libc::c_int) -> std::io::Result<()> {
        // SAFETY: 见函数注释；flags 由调用方以常量组合传入。
        let rc = unsafe { libc::unshare(flags) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// 写单行文本到 `/proc/self/uid_map` / `gid_map` / `setgroups`。
    ///
    /// SAFETY: 仅调用 `libc::open`/`write`/`close`，路径固定于 /proc/self，
    /// 不触碰内存布局；失败路径关闭 fd 后返回。
    pub fn write_proc_string(path: &str, content: &str) -> std::io::Result<()> {
        // &str 无 NUL 结尾，open 需要的是 C 字符串；直接 cast 会读越界。
        let c_path = std::ffi::CString::new(path).map_err(|_| std::io::ErrorKind::InvalidInput)?;
        // SAFETY: open/write/close 组合，见上。
        let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_WRONLY | libc::O_TRUNC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let bytes = content.as_bytes();
        let mut written = 0usize;
        while written < bytes.len() {
            // SAFETY: fd 来自上方 open，缓冲区在循环内有效。
            let n =
                unsafe { libc::write(fd, bytes[written..].as_ptr().cast(), bytes.len() - written) };
            if n <= 0 {
                // SAFETY: fd 有效。
                unsafe { libc::close(fd) };
                return Err(std::io::Error::last_os_error());
            }
            written += n as usize;
        }
        // SAFETY: fd 有效。
        unsafe { libc::close(fd) };
        Ok(())
    }

    /// `mount(source, target, fstype, flags, data)` 薄封装。
    ///
    /// SAFETY: 所有指针要么是调用方传入的以 NUL 结尾的 CString，
    /// 要么是允许为空的内核参数（fstype/data）；不持有跨调用引用。
    pub fn mount(
        source: Option<&std::ffi::CStr>,
        target: &std::ffi::CStr,
        fstype: Option<&std::ffi::CStr>,
        flags: libc::c_ulong,
        data: Option<&std::ffi::CStr>,
    ) -> std::io::Result<()> {
        let source = source.map(|s| s.as_ptr()).unwrap_or_else(std::ptr::null);
        let fstype = fstype.map(|s| s.as_ptr()).unwrap_or_else(std::ptr::null);
        let data = data
            .map(|s| s.as_ptr().cast())
            .unwrap_or_else(std::ptr::null);
        // SAFETY: 指针均以 NUL 结尾或为 null，符合 mount(2) 契约。
        let rc = unsafe { libc::mount(source, target.as_ptr(), fstype, flags, data) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// `mount_setattr` + `open_tree`：把已挂载子树设为只读（AT_RECURSIVE）。
    /// 需要 Linux 5.2+/5.12+（open_tree 5.2，mount_setattr 5.12）。返回 errno 错误。
    ///
    /// 注：经 `syscall(SYS_open_tree, ...)` 直呼内核，不用 glibc 封装——
    /// open_tree/mount_setattr/move_mount 的 libc 封装要 glibc 2.36+（Ubuntu 22.04
    /// 是 2.35），用封装会把「运行时内核支持」错收窄成「链接期 glibc 版本」，
    /// CI 与老发行版都会在链接期炸。
    ///
    /// SAFETY: `open_tree` 返回新 fd 或负数；`mount_setattr` 只消费该 fd 与
    /// 栈上结构体；失败路径关闭 fd。
    pub fn mount_readonly_recursive(target: &std::path::Path) -> std::io::Result<()> {
        let target_c = std::ffi::CString::new(target.as_os_str().as_encoded_bytes())
            .map_err(|_| std::io::Error::other("path contains NUL"))?;
        // SAFETY: syscall 变参调用，参数个数/类型与 SYS_open_tree 原型一致
        // (int, const char*, unsigned int)；open_tree(OPEN_TREE_CLONE|CLOEXEC)
        // 仅读路径，AT_RECURSIVE 要求 clone 子树。返回 fd 或负数 errno。
        let fd = unsafe {
            libc::syscall(
                libc::SYS_open_tree,
                libc::AT_FDCWD,
                target_c.as_ptr(),
                libc::OPEN_TREE_CLONE | libc::OPEN_TREE_CLOEXEC | libc::AT_RECURSIVE as u32,
            )
        } as std::os::raw::c_int;
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut attr: libc::mount_attr = unsafe { std::mem::zeroed() };
        attr.attr_set = libc::MOUNT_ATTR_RDONLY
            | libc::MOUNT_ATTR_NOSUID
            | libc::MOUNT_ATTR_NODEV
            | libc::MOUNT_ATTR_NOEXEC;
        attr.attr_clr = 0;
        attr.propagation = 0;
        let empty = c"";
        // SAFETY: syscall 变参调用，参数与 SYS_mount_setattr 原型一致
        // (int, const char*, unsigned int, struct mount_attr*, size_t)；
        // fd 有效、attr 为栈上合法结构体、size 匹配；失败路径关闭 fd。
        let rc = unsafe {
            libc::syscall(
                libc::SYS_mount_setattr,
                fd,
                empty.as_ptr(),
                // AT_EMPTY_PATH：fd 是 detached tree，必须显式声明空路径。
                // 内核 7.0 起（空路径不声明即 ENOENT）；旧内核兼容同一标志。
                (libc::AT_EMPTY_PATH | libc::AT_RECURSIVE) as u32,
                std::ptr::addr_of_mut!(attr),
                std::mem::size_of::<libc::mount_attr>(),
            )
        } as std::os::raw::c_long;
        if rc != 0 {
            // SAFETY: fd 有效。
            unsafe { libc::close(fd) };
            return Err(std::io::Error::last_os_error());
        }
        // 把 clone 出来的只读子树挂回原位（move_mount）；必须先于 close(fd)。
        // SAFETY: syscall 变参调用，参数与 SYS_move_mount 原型一致
        // (int, const char*, int, const char*, unsigned int)；两端均以 NUL 结尾
        // 路径；move_mount 不触碰其他内核状态。
        let rc = unsafe {
            libc::syscall(
                libc::SYS_move_mount,
                fd,
                empty.as_ptr(),
                libc::AT_FDCWD,
                target_c.as_ptr(),
                // detached tree 源端同样要求 F_EMPTY_PATH（内核 7.0 起 ENOENT）。
                libc::MOVE_MOUNT_F_EMPTY_PATH,
            )
        } as std::os::raw::c_long;
        // SAFETY: fd 有效。
        unsafe { libc::close(fd) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// `prctl(PR_SET_PDEATHSIG)`：父进程退出时收到信号（relay 生命周期联动）。
    ///
    /// SAFETY: 两个整型参数，无指针。
    pub fn set_parent_death_signal(
        signal: libc::c_int,
        expected_parent: libc::pid_t,
    ) -> std::io::Result<()> {
        // PDEATHSIG 只覆盖设置之后的父进程退出，PID 对照也覆盖设置前后的竞态。
        // SAFETY: getppid 无参数，只读取当前进程的父进程编号。
        if unsafe { libc::getppid() } != expected_parent {
            return Err(std::io::Error::other(
                "parent exited before death signal setup",
            ));
        }
        // SAFETY: 见函数注释。
        let rc = unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, signal, 0, 0, 0) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: 同上。若父进程在检查和 prctl 之间退出，这里会看到重托管后的 PID。
        if unsafe { libc::getppid() } != expected_parent {
            return Err(std::io::Error::other(
                "parent exited during death signal setup",
            ));
        }
        Ok(())
    }

    /// 收 capabilities：`prctl(PR_SET_KEEPCAPS, 0)` + capset 全清。
    /// user namespace 内 exec 前调用，确保目标无可 inherit 能力。
    ///
    /// SAFETY: capset 参数为版本头 + 栈上结构体数组，大小匹配；无指针留存。
    pub fn drop_all_capabilities() -> std::io::Result<()> {
        // SAFETY: 整型参数。
        let rc = unsafe { libc::prctl(libc::PR_SET_KEEPCAPS, 0, 0, 0, 0) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut header = libc::__user_cap_header_struct {
            version: libc::_LINUX_CAPABILITY_VERSION_3,
            pid: 0,
        };
        // 两张 capability 集（0..64 位），全零即全清。
        let mut data = [
            libc::__user_cap_data_struct {
                effective: 0,
                permitted: 0,
                inheritable: 0,
            },
            libc::__user_cap_data_struct {
                effective: 0,
                permitted: 0,
                inheritable: 0,
            },
        ];
        // SAFETY: header/data 均为栈上合法结构，数量 2 对应 V3 的 64 位。
        let rc = unsafe { libc::capset(&mut header, data.as_mut_ptr()) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// 关闭 std 之外的所有继承 fd（design D4.4「不继承额外 fd」）。
    ///
    /// SAFETY: `close_range` 是内核 5.9+ 的纯 fd 操作；失败时回退逐 fd close。
    pub fn close_inherited_fds() -> std::io::Result<()> {
        close_inherited_fds_except(None)
    }

    /// 同 close_inherited_fds，但保留 keep_fd（exec 信号管道）；None 即全关。
    pub fn close_inherited_fds_except(
        keep_fd: impl Into<Option<libc::c_int>>,
    ) -> std::io::Result<()> {
        let keep_fd: Option<libc::c_int> = keep_fd.into();
        // 保留单个 fd 与 close_range 组合语义复杂，直接逐个 close；fd 数量
        // 有限（_SC_OPEN_MAX）可接受。
        let limit = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
        let limit = if limit < 0 { 4096 } else { limit };
        for fd in 3..limit {
            if Some(fd as libc::c_int) == keep_fd {
                continue;
            }
            // SAFETY: fd 为递增整数，close 幂等安全。
            unsafe { libc::close(fd as libc::c_int) };
        }
        Ok(())
    }

    /// exec 目标命令（argv 原始字节）。仅在全部限制安装完成后调用；
    /// 成功不返回，失败返回 errno。环境继承 helper 进程自身 environ
    /// （launcher 已按调用方环境重建）。
    ///
    /// SAFETY: argv 指针数组由 CString 构造、以 null 结尾；execv 替换进程映像，
    /// 调用前无其他线程（helper 单线程）。
    pub fn exec_target(argv: &[Vec<u8>]) -> std::io::Error {
        let mut cstrings: Vec<std::ffi::CString> = Vec::with_capacity(argv.len());
        for arg in argv {
            match std::ffi::CString::new(arg.as_slice()) {
                Ok(c) => cstrings.push(c),
                Err(_) => return std::io::Error::other("argv contains NUL"),
            }
        }
        if cstrings.is_empty() {
            return std::io::Error::other("empty argv");
        }
        let mut pointers: Vec<*const libc::c_char> = cstrings.iter().map(|c| c.as_ptr()).collect();
        pointers.push(std::ptr::null());
        // SAFETY: 指针数组以 null 结尾；execv 语义即替换映像，失败才返回。
        unsafe { libc::execv(cstrings[0].as_ptr(), pointers.as_ptr()) };
        let mut exec_err = std::io::Error::last_os_error();
        // 内核 7.0 起 close→execv 的 i_writecount 释放有微秒级延迟：刚写完
        // 即 exec 的脚本会撞 ETXTBSY（实测 200µs 后必落定），单次重试留足余量。
        if exec_err.raw_os_error() == Some(libc::ETXTBSY) {
            let ts = libc::timespec {
                tv_sec: 0,
                tv_nsec: 50_000_000,
            };
            // SAFETY: nanosleep 纯等待，无副作用。
            unsafe { libc::nanosleep(&ts, std::ptr::null_mut()) };
            // SAFETY: 同上，参数与首次调用一致。
            unsafe { libc::execv(cstrings[0].as_ptr(), pointers.as_ptr()) };
            exec_err = std::io::Error::last_os_error();
        }
        exec_err
    }

    /// 以真实字节读 stdin 到上限（超限即错，不静默截断）。
    pub fn read_request_bytes() -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut stdin = std::io::stdin().lock();
        loop {
            let n = stdin.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.len() > super::HELPER_REQUEST_MAX_BYTES {
                return Err(std::io::Error::other("helper request exceeds size cap"));
            }
        }
        Ok(buf)
    }

    /// `fork(2)`：relay 进程拉起。返回子进程 true / 父进程 false。
    ///
    /// SAFETY: fork 后父子各自串行执行；调用点在 helper 单线程上下文，
    /// fork 前无堆上锁持有（前序步骤全部返回后调用）。
    pub fn fork() -> std::io::Result<bool> {
        // SAFETY: 见函数注释。
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(pid == 0)
    }

    /// `readlink("/proc/self/exe")`：当前可执行文件真实路径（原始字节）。
    ///
    /// SAFETY: 仅 readlink 一个内核调用，缓冲区堆上固定大小。
    pub fn read_self_exe() -> std::io::Result<Vec<u8>> {
        let mut buffer = vec![0u8; 4096];
        // SAFETY: 缓冲区与长度匹配；readlink 不写越界。
        let n = unsafe {
            libc::readlink(
                c"/proc/self/exe".as_ptr().cast(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
            )
        };
        if n < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let n = n as usize;
        if n >= buffer.len() {
            return Err(std::io::Error::other("/proc/self/exe truncated"));
        }
        buffer.truncate(n);
        Ok(buffer)
    }

    /// 拉起 loopback 接口（namespace 内网络默认 DOWN）。
    ///
    /// SAFETY: ioctl(SIOCGIFFLAGS/SIOCSIFFLAGS) 只消费栈上 ifreq 结构；
    /// 失败路径关闭 socket fd。
    pub fn network_if_up(name: &std::ffi::CStr) -> std::io::Result<()> {
        // SAFETY: socket(AF_INET, SOCK_DGRAM, 0) 是 ioctl 网络操作的标准套子。
        let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut ifr: libc::ifreq = unsafe { std::mem::zeroed() };
        let name_bytes = name.to_bytes();
        if name_bytes.len() >= ifr.ifr_name.len() {
            // SAFETY: fd 有效。
            unsafe { libc::close(fd) };
            return Err(std::io::Error::other("interface name too long"));
        }
        // libc gnu 目标 c_char = i8：逐字节转换后拷入 ifr_name。
        let name_i8: Vec<libc::c_char> = name_bytes.iter().map(|&b| b as libc::c_char).collect();
        ifr.ifr_name[..name_i8.len()].copy_from_slice(&name_i8);
        // SAFETY: ifr 为栈上合法结构；SIOCGIFFLAGS 只写 ifr。
        let rc = unsafe { libc::ioctl(fd, libc::SIOCGIFFLAGS, &mut ifr) };
        if rc != 0 {
            // SAFETY: fd 有效。
            unsafe { libc::close(fd) };
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: ifr_ifru 反映联合布局；置 IFF_UP 后回写。
        unsafe {
            (*std::ptr::addr_of_mut!(ifr.ifr_ifru)).ifru_flags |= libc::IFF_UP as i16;
        }
        // SAFETY: SIOCSIFFLAGS 只读 ifr。
        let rc = unsafe { libc::ioctl(fd, libc::SIOCSIFFLAGS, &mut ifr) };
        // SAFETY: fd 有效。
        unsafe { libc::close(fd) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod orchestration {
    //! helper 编排（ADR-0020 D2/D4/D5）。仅 Linux 编译。

    use super::{HELPER_READY_FD, HelperLaunchRequest, HelperProtocolError};
    use crate::linux;
    use crate::policy::SandboxPolicy;
    use crate::policy::readonly_roots;
    use std::io::Write as _;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    /// relay 首连就绪等待上限。
    const RELAY_READY_TIMEOUT: Duration = Duration::from_secs(2);
    const RELAY_READY_POLL: Duration = Duration::from_millis(10);

    /// git 元数据挂载目标校验（ADR-0020 D4.2，fail closed）：
    /// 目录型 = 原路径自身；文件型（worktree）= 解析 `gitdir: <path>`，
    /// 相对 workspace 解析、canonicalize、拒绝 symlink 原路径，
    /// 目标须落在 workspace 内或路径含 `.git` 分量。
    pub(crate) fn validate_git_metadata(
        workspace: &Path,
        git_metadata: &[u8],
    ) -> Result<PathBuf, String> {
        let metadata = PathBuf::from(
            <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(git_metadata),
        );
        let lstat = std::fs::symlink_metadata(&metadata)
            .map_err(|e| format!("git metadata {}: {e}", metadata.display()))?;
        if lstat.file_type().is_symlink() {
            // 拒符号链接：挂载点可被诱骗指向任意目录（design D4.2）。
            return Err(format!("git metadata {} is a symlink", metadata.display()));
        }
        if lstat.is_dir() {
            return Ok(metadata);
        }
        // 文件型（worktree `.git` 文件）：解析 gitdir 指向。
        let text = std::fs::read_to_string(&metadata)
            .map_err(|e| format!("git metadata {}: {e}", metadata.display()))?;
        let target = text
            .lines()
            .find_map(|line| line.strip_prefix("gitdir: "))
            .map(str::trim)
            .ok_or_else(|| format!("git metadata {} is not a gitdir file", metadata.display()))?;
        let resolved = if Path::new(target).is_absolute() {
            PathBuf::from(target)
        } else {
            workspace.join(target)
        };
        let canonical = resolved
            .canonicalize()
            .map_err(|e| format!("git metadata target {}: {e}", resolved.display()))?;
        // 目标须在 workspace 内，或路径含 `.git` 分量（worktree 元数据目录）。
        let in_workspace = canonical.starts_with(workspace);
        let has_git_component = canonical.components().any(|c| c.as_os_str() == ".git");
        if !in_workspace && !has_git_component {
            return Err(format!(
                "git metadata target {} is outside the workspace and not a .git directory",
                canonical.display()
            ));
        }
        Ok(canonical)
    }

    /// 隐藏模式入口（`dilu --dilu-sandbox-helper`）：读请求 → 建 namespace →
    /// 挂载 → relay → 限制 → exec。任何失败 exit 非零，目标不执行（fail closed）。
    /// helper 分发入口（main.rs 隐藏模式调用）。仅 Linux 编译；非 Linux
    /// 由 lib.rs 提供跨平台 stub，main.rs 的分发守卫同样只在 Linux 生效。
    pub fn run_helper() -> ! {
        if let Err(error) = run_helper_inner() {
            eprintln!("dilu-sandbox-helper: {error}");
            std::process::exit(1);
        }
        unreachable!("run_helper_inner execs or exits")
    }

    fn run_helper_inner() -> Result<(), HelperStepError> {
        let expected_parent = std::env::args_os()
            .nth(2)
            .and_then(|value| value.into_string().ok())
            .and_then(|value| value.parse::<libc::pid_t>().ok())
            .ok_or_else(|| HelperStepError::Setup("launcher PID is missing or invalid".into()))?;
        super::sys::set_parent_death_signal(libc::SIGKILL, expected_parent)
            .map_err(|e| HelperStepError::Setup(format!("pdeathsig: {e}")))?;
        let bytes = super::sys::read_request_bytes().map_err(HelperStepError::Request)?;
        let launch = HelperLaunchRequest::decode(&bytes).map_err(|e: HelperProtocolError| {
            HelperStepError::Request(std::io::Error::other(e.to_string()))
        })?;
        let request = &launch.request;
        let workspace = PathBuf::from(std::ffi::OsStr::from_bytes(&request.workspace));
        if !workspace.is_dir() {
            return Err(HelperStepError::Setup(format!(
                "workspace {} is not a directory",
                workspace.display()
            )));
        }
        if request.relay_port > 0 && request.bridge_socket.is_empty() {
            return Err(HelperStepError::Setup(
                "egress relay requested without bridge socket".to_owned(),
            ));
        }
        // 空 git 元数据 = 无挂载（workspace 无 .git）；非空必须通过校验。
        let git_target = if request.git_metadata.is_empty() {
            None
        } else {
            Some(
                validate_git_metadata(&workspace, &request.git_metadata)
                    .map_err(HelperStepError::Setup)?,
            )
        };
        // getuid/getgid 返回真实 id（不受 unshare 影响），映射表直接一对一。
        // SAFETY: 两者均为无参数纯读取系统调用。
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };

        // user namespace + 单映射：helper 在新 user ns 里是 ns-root（对外仍是
        // 启动用户）；挂载与 Landlock 安装需要 ns 内 capabilities。
        super::sys::unshare(libc::CLONE_NEWUSER)
            .map_err(|e| HelperStepError::Setup(format!("user namespace: {e}")))?;
        super::sys::write_proc_string("/proc/self/setgroups", "deny")
            .map_err(|e| HelperStepError::Setup(format!("setgroups: {e}")))?;
        super::sys::write_proc_string("/proc/self/gid_map", &format!("0 {gid} 1"))
            .map_err(|e| HelperStepError::Setup(format!("gid_map: {e}")))?;
        super::sys::write_proc_string("/proc/self/uid_map", &format!("0 {uid} 1"))
            .map_err(|e| HelperStepError::Setup(format!("uid_map: {e}")))?;

        // mount namespace private：后续挂载不外泄（design D4.2）。
        super::sys::unshare(libc::CLONE_NEWNS)
            .map_err(|e| HelperStepError::Setup(format!("mount namespace: {e}")))?;
        super::sys::mount(None, c"/", None, libc::MS_PRIVATE | libc::MS_REC, None)
            .map_err(|e| HelperStepError::Setup(format!("remount private: {e}")))?;

        // git 元数据只读（目录/worktree 目标递归 RDONLY|NOSUID|NODEV|NOEXEC）。
        if let Some(target) = git_target.as_ref() {
            super::sys::mount_readonly_recursive(target)
                .map_err(|e| HelperStepError::Setup(format!("git readonly mount: {e}")))?;
        }

        // 允许完整网络时留在宿主网络；否则使用空网络命名空间，可选固定端口 relay。
        if !launch.network_enabled {
            if request.relay_port == 0 {
                super::sys::unshare(libc::CLONE_NEWNET)
                    .map_err(|e| HelperStepError::Setup(format!("network namespace: {e}")))?;
            } else {
                super::sys::unshare(libc::CLONE_NEWNET)
                    .map_err(|e| HelperStepError::Setup(format!("network namespace: {e}")))?;
                super::sys::network_if_up(c"lo")
                    .map_err(|e| HelperStepError::Setup(format!("loopback up: {e}")))?;
                // SAFETY: getpid 无参数，只读取当前 helper 的进程编号。
                let helper_pid = unsafe { libc::getpid() };
                let is_child = super::sys::fork()
                    .map_err(|e| HelperStepError::Setup(format!("relay fork: {e}")))?;
                if is_child {
                    run_relay_inner(request.relay_port, &request.bridge_socket, helper_pid);
                }
                wait_relay_ready(request.relay_port)?;
            }
        }

        // Landlock + seccomp（复用 linux.rs 构造器，helper 进程内安装）。
        // 装配失败在 readiness 之前：父侧按「readiness 前死亡」归因，不走
        // exec 信号通道（P2 协议二义修复的前半：ready 语义后移到装配完成）。
        let mut allowed_roots = launch
            .readonly_roots
            .map(|roots| {
                roots
                    .into_iter()
                    .map(|root| PathBuf::from(std::ffi::OsStr::from_bytes(&root)))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_else(|| readonly_roots(git_target.iter().cloned().collect::<Vec<_>>()));
        if let Some(target) = git_target.as_ref()
            && !allowed_roots.contains(target)
        {
            allowed_roots.push(target.clone());
        }
        let policy = SandboxPolicy {
            workspace,
            // git 元数据已由挂载强制只读；Landlock 只读根再兜一层。
            readonly_roots: allowed_roots,
            network_enabled: launch.network_enabled,
            network_open_port: (!launch.network_enabled && request.relay_port != 0)
                .then_some(request.relay_port),
            egress_socket_path: None,
        };
        let ruleset =
            linux::prepare_landlock(&policy).map_err(|e| HelperStepError::Setup(e.to_string()))?;
        let filter = if launch.network_enabled {
            linux::io_uring_deny_filter()
        } else {
            linux::network_deny_filter(policy.network_open_port)
        }
        .map_err(|e| HelperStepError::Setup(e.to_string()))?;
        linux::enforce_landlock_and_seccomp(ruleset, &filter)
            .map_err(|e| HelperStepError::Setup(e.to_string()))?;

        // readiness 握手（P2 协议二义修复）：语义 = 「全部装配就绪、即将
        // exec」。此前放在 Landlock 之前，ready 后的装配失败静默 exit(1)
        // 会让父侧把 EOF 误读为启动成功（死子进程 + 真实原因丢失）。
        notify_parent_ready().map_err(|e| HelperStepError::Setup(e.to_string()))?;

        // ready 之后的一切失败都必须先向 exec 信号 fd 写错误字节再退出：
        // 父侧把 EOF 单义绑定「exec 成功」（O_CLOEXEC 内核关写端）。
        let finalize = || -> Result<(), HelperStepError> {
            // exec 前收尾：收 caps、关继承 fd（握手 fd 随之 EOF，但 exec 信号
            // fd 必须保留——exec 成功 = 内核 O_CLOEXEC 关它，失败 = 本进程写字节）。
            super::sys::drop_all_capabilities()
                .map_err(|e| HelperStepError::Setup(format!("capdrop: {e}")))?;
            super::sys::close_inherited_fds_except(super::HELPER_EXEC_FD)
                .map_err(|e| HelperStepError::Setup(format!("close fds: {e}")))?;
            // dup2 会清掉 HELPER_EXEC_FD 的 O_CLOEXEC（launcher 侧 pipe2 的标志管
            // 不到 dup 出来的新 fd）；exec 成功必须由内核关它（EOF=成功信号），
            // 否则信号 fd 泄漏进目标，launcher 等不到 EOF（真机复验发现）。
            // SAFETY: fcntl 单调用；fd 为父侧注入的合法管道写端。
            if unsafe { libc::fcntl(super::HELPER_EXEC_FD, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
                return Err(HelperStepError::Setup(
                    std::io::Error::last_os_error().to_string(),
                ));
            }
            Ok(())
        };
        if let Err(error) = finalize() {
            notify_exec_failure();
            return Err(error);
        }
        let exec_error = super::sys::exec_target(&request.target_argv);
        // exec 失败：向父进程发错误字节再退出（父侧据此与"目标正常退出"区分）。
        notify_exec_failure();
        Err(HelperStepError::Exec(exec_error))
    }

    /// ready 之后统一错误字节：父侧 wait_exec_signal 据此与「exec 成功
    /// （EOF）」区分，读 stderr 归因。SAFETY: HELPER_EXEC_FD 为父侧注入的
    /// 合法管道写端；写失败不影响退出码。
    fn notify_exec_failure() {
        unsafe {
            let byte = [1u8];
            let _ = libc::write(super::HELPER_EXEC_FD, byte.as_ptr().cast(), 1);
        }
    }

    /// relay 子进程主体（helper fork 出的分支）：收 capabilities 后在 namespace
    /// 内固定端口循环转发；helper 父进程（后续 exec 成目标）退出时 PDEATHSIG
    /// 收掉 relay。成功时不返回。
    fn run_relay_inner(port: u16, bridge_socket: &[u8], expected_parent: libc::pid_t) -> ! {
        let bridge = PathBuf::from(std::ffi::OsStr::from_bytes(bridge_socket));
        let setup = || -> std::io::Result<()> {
            // 关掉继承的握手管道：relay 长期存活，若持有 exec 信号 fd，
            // launcher 会永远等不到 EOF（egress 模式启动超时的根因）。
            super::sys::close_inherited_fds()?;
            super::sys::set_parent_death_signal(libc::SIGKILL, expected_parent)?;
            super::sys::drop_all_capabilities()?;
            // relay 由 Drop 收尾；下方休眠循环永不返回，句柄保持存活。
            let _relay = dilu_egress::NamespaceRelay::spawn_fixed(
                std::net::IpAddr::from([127, 0, 0, 1]),
                port,
                &bridge,
            )?;
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        };
        if let Err(error) = setup() {
            eprintln!("dilu-sandbox-relay: {error}");
            std::process::exit(1);
        }
        unreachable!("relay loop never returns Ok")
    }

    /// 轮询 TCP 连通确认 relay 就绪；超时报错（fail closed）。
    fn wait_relay_ready(port: u16) -> Result<(), HelperStepError> {
        let deadline = Instant::now() + RELAY_READY_TIMEOUT;
        loop {
            match std::net::TcpStream::connect(("127.0.0.1", port)) {
                Ok(stream) => {
                    drop(stream);
                    return Ok(());
                }
                Err(error) if Instant::now() >= deadline => {
                    return Err(HelperStepError::Setup(format!(
                        "relay did not become ready: {error}"
                    )));
                }
                Err(_) => std::thread::sleep(RELAY_READY_POLL),
            }
        }
    }

    /// readiness 握手：向固定 fd 100 写一个字节（exec/退出时关闭，父进程读到 EOF）。
    fn notify_parent_ready() -> Result<(), std::io::Error> {
        use std::os::unix::io::FromRawFd;
        // SAFETY: fd 100 由 launcher pre_exec dup2 的 pipe 写端而来，仅存在于
        // helper 启动早期；此处只写一个字节后交由 exec/close 收尾。
        let mut file = unsafe { <std::fs::File as FromRawFd>::from_raw_fd(HELPER_READY_FD) };
        file.write_all(b"\x01")
    }

    /// helper 步骤错误：Request / Setup / Exec 三类，全部致命。
    #[derive(Debug)]
    enum HelperStepError {
        Request(std::io::Error),
        Setup(String),
        Exec(std::io::Error),
    }

    impl std::fmt::Display for HelperStepError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::Request(e) => write!(f, "request: {e}"),
                Self::Setup(s) => write!(f, "setup: {s}"),
                Self::Exec(e) => write!(f, "exec: {e}"),
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub use orchestration::run_helper;

/// 非 Linux 平台不存在 helper：main.rs 守卫已保证不会调到这里。
#[cfg(not(target_os = "linux"))]
pub fn run_helper() -> ! {
    unreachable!("sandbox helper is Linux-only (ADR-0020)")
}

#[cfg(all(test, target_os = "linux"))]
mod launch_protocol_tests {
    use super::{HELPER_PROTOCOL_VERSION, HelperLaunchRequest, HelperRequest};

    #[test]
    fn launch_protocol_roundtrip_preserves_network_and_readonly_roots() {
        let launch = HelperLaunchRequest::new(
            HelperRequest {
                version: HELPER_PROTOCOL_VERSION,
                relay_port: 0,
                bridge_socket: Vec::new(),
                workspace: b"/ws".to_vec(),
                git_metadata: b"/ws/.git".to_vec(),
                target_argv: vec![b"/bin/true".to_vec()],
            },
            true,
            vec![b"/usr/share".to_vec(), b"/ws/vendor\xff".to_vec()],
        );
        let bytes = launch.encode().expect("encode launch request");
        assert_eq!(HelperLaunchRequest::decode(&bytes), Ok(launch));
    }

    #[test]
    fn launch_protocol_accepts_legacy_public_request() {
        let request = HelperRequest {
            version: HELPER_PROTOCOL_VERSION,
            relay_port: 0,
            bridge_socket: Vec::new(),
            workspace: b"/ws".to_vec(),
            git_metadata: Vec::new(),
            target_argv: vec![b"/bin/true".to_vec()],
        };
        let bytes = request.encode().expect("encode legacy request");
        let decoded = HelperLaunchRequest::decode(&bytes).expect("decode legacy request");
        assert_eq!(decoded.request, request);
        assert!(!decoded.network_enabled);
        assert_eq!(decoded.readonly_roots, None);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
    use super::sys;
    use super::{
        HELPER_PROTOCOL_VERSION, HELPER_REQUEST_MAX_BYTES, HelperProtocolError, HelperRequest,
    };

    #[test]
    fn protocol_roundtrip_preserves_raw_bytes() {
        let request = HelperRequest {
            version: HELPER_PROTOCOL_VERSION,
            relay_port: 45678,
            bridge_socket: b"/tmp/not-utf8-\xff\xfe.sock".to_vec(),
            workspace: b"/ws\xfe".to_vec(),
            git_metadata: b"/ws/.git".to_vec(),
            target_argv: vec![b"/bin/sh\xfe".to_vec(), b"-c".to_vec(), b"true".to_vec()],
        };
        let encoded = request.encode().expect("encode");
        assert!(encoded.len() <= HELPER_REQUEST_MAX_BYTES);
        let decoded = HelperRequest::decode(&encoded).expect("decode");
        assert_eq!(decoded, request);
    }

    #[test]
    fn protocol_rejects_truncated_and_oversized() {
        let request = HelperRequest {
            version: HELPER_PROTOCOL_VERSION,
            relay_port: 0,
            bridge_socket: Vec::new(),
            workspace: b"/ws".to_vec(),
            git_metadata: Vec::new(),
            target_argv: vec![b"true".to_vec()],
        };
        let encoded = request.encode().expect("encode");
        assert_eq!(
            HelperRequest::decode(&encoded[..encoded.len() - 1]),
            Err(HelperProtocolError::Truncated)
        );
        let mut encoded_plus_one = encoded.clone();
        encoded_plus_one.push(0u8);
        assert_eq!(
            HelperRequest::decode(&encoded_plus_one),
            Err(HelperProtocolError::Trailing(
                encoded.len(),
                encoded_plus_one.len()
            ))
        );
        let version_bump = HelperRequest {
            version: 99,
            ..request
        };
        assert_eq!(version_bump.encode(), Err(HelperProtocolError::Version(99)));
    }

    /// git 元数据校验（ADR-0020 D4.2）：普通目录 / worktree gitdir 文件放行，
    /// symlink 原路径与 workspace 外非 .git 目标拒绝。需 Linux 主机（文件系统）。
    #[test]
    fn validate_git_metadata_accepts_repo_and_worktree_rejects_symlink() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(workspace.join(".git")).expect("mkdir");
        // 目录型：原路径直接放行。
        let repo = super::orchestration::validate_git_metadata(
            &workspace,
            workspace.join(".git").as_os_str().as_encoded_bytes(),
        );
        assert_eq!(repo.expect("repo .git"), workspace.join(".git"));

        // 合法 worktree：gitdir 文件指向 workspace 内目录。
        std::fs::remove_dir_all(workspace.join(".git")).expect("rm");
        std::fs::write(
            workspace.join(".git"),
            format!("gitdir: {}\n", workspace.join(".git").display()),
        )
        .expect("write gitdir file");
        let worktree = super::orchestration::validate_git_metadata(
            &workspace,
            workspace.join(".git").as_os_str().as_encoded_bytes(),
        );
        assert!(
            worktree.is_ok(),
            "workspace-internal gitdir must pass: {worktree:?}"
        );

        // symlink 原路径拒绝。
        let external = dir.path().join("store.git");
        std::fs::create_dir_all(&external).expect("mkdir");
        std::fs::remove_file(workspace.join(".git")).expect("rm");
        std::os::unix::fs::symlink(&external, workspace.join(".git")).expect("symlink");
        let symlinked = super::orchestration::validate_git_metadata(
            &workspace,
            workspace.join(".git").as_os_str().as_encoded_bytes(),
        );
        assert!(symlinked.is_err(), "symlinked .git must be rejected");

        // workspace 外且路径无 .git 分量拒绝。
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).expect("mkdir");
        std::fs::remove_file(workspace.join(".git")).expect("rm");
        std::fs::write(
            workspace.join(".git"),
            format!("gitdir: {}\n", elsewhere.display()),
        )
        .expect("write gitdir file");
        let outside = super::orchestration::validate_git_metadata(
            &workspace,
            workspace.join(".git").as_os_str().as_encoded_bytes(),
        );
        assert!(outside.is_err(), "outside non-.git target must be rejected");
    }

    /// PDEATHSIG 与 capabilities 收回在真实内核上生效（需要 Linux 主机）。
    #[test]
    fn pdeathsig_and_capdrop_succeed_on_linux() {
        // SAFETY: getppid 无参数，只读取当前进程的父进程编号。
        let parent = unsafe { libc::getppid() };
        sys::set_parent_death_signal(libc::SIGKILL, parent).expect("pdeathsig");
        sys::drop_all_capabilities().expect("capset");
    }
}
