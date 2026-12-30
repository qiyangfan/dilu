//! 系统剪贴板图片读取（image-input）。
//!
//! 只读剪贴板里的位图并转成内存字节，不落临时文件。所有外部命令都有超时与
//! 输出上限，避免剪贴板异常或工具挂起阻塞界面。

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use dilu_core::{IMAGE_MAX_BYTES, ImageAttachment, detect_image_media_type};

/// 单次命令输出上限：略高于单图上限，便于校验阶段给出“过大”而不是无限读取。
const MAX_OUTPUT_BYTES: usize = 20 * 1024 * 1024 + 1;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(3);

#[cfg(any(test, target_os = "windows", all(unix, not(target_os = "macos"))))]
const POWERSHELL_SCRIPT: &str = "Add-Type -AssemblyName System.Windows.Forms; Add-Type -AssemblyName System.Drawing; $img=[System.Windows.Forms.Clipboard]::GetImage(); if ($img -eq $null) { exit 2 }; $ms=New-Object System.IO.MemoryStream; $img.Save($ms,[System.Drawing.Imaging.ImageFormat]::Png); [Convert]::ToBase64String($ms.ToArray())";

#[cfg(any(test, target_os = "macos"))]
const APPLESCRIPT_PNG: &str = "on run\n  try\n    set pngData to the clipboard as «class PNGf»\n    return pngData\n  on error\n    return \"NOIMAGE\"\n  end try\nend run";

#[derive(Debug, PartialEq, Eq)]
pub enum ClipboardImage {
    /// 剪贴板里有可用图片。
    Image(ImageAttachment),
    /// 剪贴板可读但没有图片（纯文本、空或用户取消）。
    NoImage,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ClipboardError {
    /// 平台没有任何可用的读取命令。
    Unavailable,
    /// 命令失败、超时或返回了无法识别的数据。
    Failed(String),
}

/// 把原始图片字节包装成附件；格式不支持或超出限制时返回失败而不是猜。
pub fn image_from_bytes(bytes: Vec<u8>, name: String) -> Result<ImageAttachment, ClipboardError> {
    if bytes.is_empty() {
        return Err(ClipboardError::Failed("empty image data".to_string()));
    }
    if bytes.len() > IMAGE_MAX_BYTES {
        return Err(ClipboardError::Failed(
            "clipboard image exceeds size limit".to_string(),
        ));
    }
    let media_type = detect_image_media_type(&bytes)
        .ok_or_else(|| ClipboardError::Failed("unsupported image data".to_string()))?;
    Ok(ImageAttachment::from_bytes(media_type, Some(name), bytes))
}

/// 在后台线程读取系统剪贴板图片；结果经 channel 回传，不阻塞 TUI 事件循环。
pub fn spawn_clipboard_reader() -> mpsc::Receiver<Result<ClipboardImage, ClipboardError>> {
    let (sender, receiver) = mpsc::channel();
    let thread_sender = sender.clone();
    if let Err(error) = std::thread::Builder::new()
        .name("dilu-clipboard".to_string())
        .spawn(move || {
            let _ = thread_sender.send(read_clipboard_image());
        })
    {
        let _ = sender.send(Err(ClipboardError::Failed(format!(
            "failed to spawn clipboard reader: {error}"
        ))));
    }
    receiver
}

/// 按平台顺序尝试读取剪贴板图片。
pub fn read_clipboard_image() -> Result<ClipboardImage, ClipboardError> {
    read_clipboard_image_with(&SystemRunner)
}

fn read_clipboard_image_with(runner: &dyn CommandRunner) -> Result<ClipboardImage, ClipboardError> {
    #[cfg(target_os = "macos")]
    {
        read_macos(runner)
    }
    #[cfg(target_os = "windows")]
    {
        read_windows(runner)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        read_linux(runner)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", unix)))]
    {
        let _ = runner;
        Err(ClipboardError::Unavailable)
    }
}

#[cfg(any(test, target_os = "macos"))]
fn read_macos(runner: &dyn CommandRunner) -> Result<ClipboardImage, ClipboardError> {
    match runner.run("osascript", &["-e", APPLESCRIPT_PNG]) {
        CommandOutcome::Output(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            let trimmed = text.trim();
            if trimmed == "NOIMAGE" {
                return Ok(ClipboardImage::NoImage);
            }
            let decoded = parse_applescript_hex(trimmed)
                .ok_or_else(|| ClipboardError::Failed("invalid clipboard image".to_string()))?;
            finish_png(decoded)
        }
        CommandOutcome::NoImage => Ok(ClipboardImage::NoImage),
        CommandOutcome::Missing => Err(ClipboardError::Unavailable),
        CommandOutcome::Failed(detail) => Err(ClipboardError::Failed(detail)),
    }
}

#[cfg(any(test, target_os = "windows"))]
fn read_windows(runner: &dyn CommandRunner) -> Result<ClipboardImage, ClipboardError> {
    read_powershell(runner, "powershell")
}

#[cfg(any(test, all(unix, not(target_os = "macos"))))]
fn read_linux(runner: &dyn CommandRunner) -> Result<ClipboardImage, ClipboardError> {
    // Wayland 优先，其次 X11；两者失败时再尝试 WSL 的 Windows 剪贴板。
    let mut last_failure = None;
    for (program, args) in [
        ("wl-paste", &["--type", "image/png"][..]),
        (
            "xclip",
            &["-selection", "clipboard", "-t", "image/png", "-o"][..],
        ),
    ] {
        match runner.run(program, args) {
            CommandOutcome::Output(bytes) if !bytes.is_empty() => {
                return finish_png(bytes);
            }
            CommandOutcome::Output(_) => return Ok(ClipboardImage::NoImage),
            CommandOutcome::Missing => {}
            CommandOutcome::NoImage => return Ok(ClipboardImage::NoImage),
            CommandOutcome::Failed(detail) => last_failure = Some(detail),
        }
    }
    match read_powershell(runner, "powershell.exe") {
        Ok(ClipboardImage::NoImage) if last_failure.is_some() => {
            Err(ClipboardError::Failed(last_failure.unwrap_or_default()))
        }
        Err(ClipboardError::Unavailable) if last_failure.is_some() => {
            Err(ClipboardError::Failed(last_failure.unwrap_or_default()))
        }
        other => other,
    }
}

#[cfg(any(test, target_os = "windows", all(unix, not(target_os = "macos"))))]
fn read_powershell(
    runner: &dyn CommandRunner,
    program: &str,
) -> Result<ClipboardImage, ClipboardError> {
    match runner.run(
        program,
        &[
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            POWERSHELL_SCRIPT,
        ],
    ) {
        CommandOutcome::Output(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(ClipboardImage::NoImage);
            }
            let decoded = base64_decode(trimmed)
                .ok_or_else(|| ClipboardError::Failed("invalid clipboard image".to_string()))?;
            finish_png(decoded)
        }
        CommandOutcome::NoImage => Ok(ClipboardImage::NoImage),
        CommandOutcome::Missing => Err(ClipboardError::Unavailable),
        CommandOutcome::Failed(detail) => Err(ClipboardError::Failed(detail)),
    }
}

fn finish_png(bytes: Vec<u8>) -> Result<ClipboardImage, ClipboardError> {
    let extension = detect_image_media_type(&bytes)
        .map(|media_type| match media_type {
            "image/jpeg" => "jpg",
            "image/gif" => "gif",
            "image/webp" => "webp",
            _ => "png",
        })
        .unwrap_or("png");
    Ok(ClipboardImage::Image(image_from_bytes(
        bytes,
        format!("clipboard.{extension}"),
    )?))
}

/// 解析 `osascript` 对 AppleScript data 值的文本输出：`«data PNGf<hex>»`。
#[cfg(any(test, target_os = "macos"))]
fn parse_applescript_hex(input: &str) -> Option<Vec<u8>> {
    let hex = input.strip_prefix("«data PNGf")?.strip_suffix('»')?.trim();
    if hex.is_empty() || !hex.len().is_multiple_of(2) {
        return None;
    }
    let value = |byte: u8| -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    };
    let bytes = hex.as_bytes();
    let mut output = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        output.push((value(pair[0])? << 4) | value(pair[1])?);
    }
    Some(output)
}

enum CommandOutcome {
    Output(Vec<u8>),
    NoImage,
    Missing,
    Failed(String),
}

trait CommandRunner {
    fn run(&self, program: &str, args: &[&str]) -> CommandOutcome;
}

struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&self, program: &str, args: &[&str]) -> CommandOutcome {
        run_command(program, args)
    }
}

fn run_command(program: &str, args: &[&str]) -> CommandOutcome {
    run_command_with_limits(program, args, COMMAND_TIMEOUT, MAX_OUTPUT_BYTES)
}

fn run_command_with_limits(
    program: &str,
    args: &[&str],
    timeout: Duration,
    max_output: usize,
) -> CommandOutcome {
    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return CommandOutcome::Missing;
        }
        Err(error) => return CommandOutcome::Failed(error.to_string()),
    };
    let mut stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => return CommandOutcome::Failed("stdout unavailable".to_string()),
    };
    let mut stderr = match child.stderr.take() {
        Some(stderr) => stderr,
        None => return CommandOutcome::Failed("stderr unavailable".to_string()),
    };
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout
            .by_ref()
            .take(max_output.saturating_add(1) as u64)
            .read_to_end(&mut bytes);
        bytes
    });
    let error_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.by_ref().take(8192).read_to_end(&mut bytes);
        bytes
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let bytes = reader.join().unwrap_or_default();
    let stderr_bytes = error_reader.join().unwrap_or_default();
    let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
    if bytes.len() > max_output {
        return CommandOutcome::Failed(format!("{program} output exceeded limit"));
    }
    match status {
        Some(status) if status.success() => CommandOutcome::Output(bytes),
        // PowerShell 约定退出码 2 表示剪贴板没有图片；wl-paste/xclip 约定退出码 1
        // 表示没有选区或没有请求的类型。其他命令的退出码 2 是真实失败。
        Some(status) if status.code() == Some(2) && is_powershell_program(program) => {
            CommandOutcome::NoImage
        }
        Some(status)
            if is_linux_clipboard_no_image(program, status.code(), bytes.is_empty(), &stderr) =>
        {
            CommandOutcome::NoImage
        }
        Some(status) => {
            let detail = if stderr.is_empty() {
                format!("{program} exited with {status}")
            } else {
                format!("{program} exited with {status}: {stderr}")
            };
            CommandOutcome::Failed(detail)
        }
        None => CommandOutcome::Failed(format!("{program} timed out")),
    }
}

fn command_basename(program: &str) -> &str {
    program.rsplit(['/', '\\']).next().unwrap_or(program)
}

fn is_powershell_program(program: &str) -> bool {
    let name = command_basename(program);
    name.eq_ignore_ascii_case("powershell") || name.eq_ignore_ascii_case("powershell.exe")
}

fn is_linux_clipboard_no_image(
    program: &str,
    exit_code: Option<i32>,
    stdout_empty: bool,
    stderr: &str,
) -> bool {
    let name = command_basename(program);
    if exit_code != Some(1)
        || !stdout_empty
        || !(name.eq_ignore_ascii_case("wl-paste") || name.eq_ignore_ascii_case("xclip"))
    {
        return false;
    }
    let lower = stderr.to_ascii_lowercase();
    // 显示服务器不可用是真实错误，不能伪装成“剪贴板没有图片”。
    !(lower.contains("can't open display")
        || lower.contains("cannot open display")
        || lower.contains("unable to open display")
        || lower.contains("failed to connect")
        || lower.contains("could not connect"))
}

#[cfg(any(test, target_os = "windows", all(unix, not(target_os = "macos"))))]
fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let value = |byte: u8| -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut output = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let a = value(chunk[0])?;
        let b = value(chunk[1])?;
        let c = if chunk[2] == b'=' {
            0
        } else {
            value(chunk[2])?
        };
        let d = if chunk[3] == b'=' {
            0
        } else {
            value(chunk[3])?
        };
        output.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            output.push((b << 4) | (c >> 2));
        }
        if chunk[3] != b'=' {
            output.push((c << 6) | d);
        }
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

    struct FakeRunner {
        responses: Mutex<VecDeque<(&'static str, CommandOutcome)>>,
        calls: Mutex<Vec<String>>,
    }

    impl FakeRunner {
        fn new(responses: Vec<(&'static str, CommandOutcome)>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("calls").clone()
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, program: &str, _args: &[&str]) -> CommandOutcome {
            self.calls.lock().expect("calls").push(program.to_string());
            let mut responses = self.responses.lock().expect("responses");
            match responses.pop_front() {
                Some((expected, outcome)) if expected == program => outcome,
                Some((expected, _)) => {
                    CommandOutcome::Failed(format!("expected {expected}, got {program}"))
                }
                None => CommandOutcome::Missing,
            }
        }
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02X}")).collect()
    }

    #[test]
    fn wraps_supported_image_bytes_with_detected_type() {
        let image = image_from_bytes(PNG.to_vec(), "clipboard.png".to_string())
            .expect("png should be supported");
        assert_eq!(image.media_type, "image/png");
        assert_eq!(image.name.as_deref(), Some("clipboard.png"));
        assert_eq!(&*image.data, PNG);
    }

    #[test]
    fn rejects_unknown_empty_and_oversized_bytes() {
        assert!(matches!(
            image_from_bytes(b"not an image".to_vec(), "clipboard.png".to_string()),
            Err(ClipboardError::Failed(_))
        ));
        assert!(matches!(
            image_from_bytes(Vec::new(), "clipboard.png".to_string()),
            Err(ClipboardError::Failed(_))
        ));
        let mut oversized = PNG.to_vec();
        oversized.resize(IMAGE_MAX_BYTES + 1, 0);
        assert!(matches!(
            image_from_bytes(oversized, "clipboard.png".to_string()),
            Err(ClipboardError::Failed(_))
        ));
    }

    #[test]
    fn decodes_powershell_base64_png() {
        let encoded = "iVBORw0KGgo=";
        let decoded = base64_decode(encoded).expect("valid base64");
        assert!(decoded.starts_with(b"\x89PNG\r\n\x1a\n"));
    }

    #[test]
    fn parses_macos_applescript_hex_png() {
        let output = format!("«data PNGf{}»\n", hex(PNG));
        assert_eq!(parse_applescript_hex(output.trim()).as_deref(), Some(PNG));
        assert!(parse_applescript_hex("«data PNGfZZ»").is_none());
        assert!(parse_applescript_hex("«data PNGf123»").is_none());
    }

    #[test]
    fn macos_reads_png_from_applescript_hex() {
        let runner = FakeRunner::new(vec![(
            "osascript",
            CommandOutcome::Output(format!("«data PNGf{}»", hex(PNG)).into_bytes()),
        )]);
        let result = read_macos(&runner).expect("clipboard image");
        match result {
            ClipboardImage::Image(image) => {
                assert_eq!(image.media_type, "image/png");
                assert_eq!(&*image.data, PNG);
            }
            ClipboardImage::NoImage => panic!("expected image"),
        }
        assert_eq!(runner.calls(), vec!["osascript"]);
    }

    #[test]
    fn macos_maps_no_image_and_missing_command() {
        let no_image = FakeRunner::new(vec![(
            "osascript",
            CommandOutcome::Output(b"NOIMAGE\n".to_vec()),
        )]);
        assert_eq!(read_macos(&no_image), Ok(ClipboardImage::NoImage));

        let missing = FakeRunner::new(vec![("osascript", CommandOutcome::Missing)]);
        assert_eq!(read_macos(&missing), Err(ClipboardError::Unavailable));

        let invalid = FakeRunner::new(vec![(
            "osascript",
            CommandOutcome::Output(b"not data".to_vec()),
        )]);
        assert!(matches!(
            read_macos(&invalid),
            Err(ClipboardError::Failed(_))
        ));
    }

    #[test]
    fn linux_falls_back_from_wl_paste_to_xclip() {
        let runner = FakeRunner::new(vec![
            ("wl-paste", CommandOutcome::Missing),
            ("xclip", CommandOutcome::Output(PNG.to_vec())),
        ]);
        match read_linux(&runner).expect("xclip image") {
            ClipboardImage::Image(image) => assert_eq!(&*image.data, PNG),
            ClipboardImage::NoImage => panic!("expected image"),
        }
        assert_eq!(runner.calls(), vec!["wl-paste", "xclip"]);
    }

    #[test]
    fn linux_falls_back_to_wsl_powershell() {
        let encoded = base64_encode_for_test(PNG);
        let runner = FakeRunner::new(vec![
            ("wl-paste", CommandOutcome::Missing),
            ("xclip", CommandOutcome::Missing),
            (
                "powershell.exe",
                CommandOutcome::Output(encoded.into_bytes()),
            ),
        ]);
        match read_linux(&runner).expect("powershell image") {
            ClipboardImage::Image(image) => assert_eq!(&*image.data, PNG),
            ClipboardImage::NoImage => panic!("expected image"),
        }
        assert_eq!(runner.calls(), vec!["wl-paste", "xclip", "powershell.exe"]);
    }

    #[test]
    fn windows_powershell_no_image_and_exit_code() {
        let runner = FakeRunner::new(vec![("powershell", CommandOutcome::NoImage)]);
        assert_eq!(read_windows(&runner), Ok(ClipboardImage::NoImage));

        let failing = FakeRunner::new(vec![(
            "powershell",
            CommandOutcome::Failed("powershell exited with 1".to_string()),
        )]);
        assert!(matches!(
            read_windows(&failing),
            Err(ClipboardError::Failed(_))
        ));
    }

    #[test]
    fn linux_reports_unavailable_when_all_readers_missing() {
        let runner = FakeRunner::new(vec![
            ("wl-paste", CommandOutcome::Missing),
            ("xclip", CommandOutcome::Missing),
            ("powershell.exe", CommandOutcome::Missing),
        ]);
        assert_eq!(read_linux(&runner), Err(ClipboardError::Unavailable));
    }

    #[test]
    fn linux_exit_one_without_stdout_is_no_image_but_display_failure_is_not() {
        assert!(is_linux_clipboard_no_image("wl-paste", Some(1), true, ""));
        assert!(is_linux_clipboard_no_image(
            "xclip",
            Some(1),
            true,
            "Error: target image/png not available"
        ));
        assert!(!is_linux_clipboard_no_image(
            "xclip",
            Some(1),
            true,
            "Error: Can't open display: :0"
        ));
        assert!(!is_linux_clipboard_no_image(
            "wl-paste",
            Some(1),
            true,
            "Failed to connect to a Wayland server"
        ));
        assert!(!is_linux_clipboard_no_image("osascript", Some(1), true, ""));
        assert!(!is_linux_clipboard_no_image(
            "xclip",
            Some(1),
            false,
            "Error: target image/png not available"
        ));
    }

    #[test]
    fn linux_empty_success_output_means_no_image() {
        let runner = FakeRunner::new(vec![
            ("wl-paste", CommandOutcome::Output(Vec::new())),
            ("xclip", CommandOutcome::Missing),
            ("powershell.exe", CommandOutcome::Missing),
        ]);
        assert_eq!(read_linux(&runner), Ok(ClipboardImage::NoImage));
    }

    #[test]
    fn failed_command_detail_includes_stderr() {
        let failed = run_command_with_limits(
            "sh",
            &["-c", "echo boom >&2; exit 3"],
            Duration::from_secs(2),
            1024,
        );
        assert!(
            matches!(failed, CommandOutcome::Failed(detail) if detail.contains("boom") && detail.contains("exited")),
            "stderr should be included in the failure detail"
        );
    }

    #[test]
    fn only_powershell_exit_code_two_means_no_image() {
        assert!(is_powershell_program("powershell"));
        assert!(is_powershell_program(
            "C:\\Windows\\System32\\powershell.exe"
        ));
        assert!(!is_powershell_program("xclip"));
        assert!(!is_powershell_program("wl-paste"));
        let failed = run_command_with_limits("sh", &["-c", "exit 2"], Duration::from_secs(2), 1024);
        assert!(
            matches!(failed, CommandOutcome::Failed(detail) if detail.contains("exited")),
            "non-PowerShell exit code 2 must not be treated as no image"
        );
    }

    #[test]
    fn command_runner_enforces_timeout_and_output_limit() {
        let timeout =
            run_command_with_limits("sh", &["-c", "sleep 5"], Duration::from_millis(100), 1024);
        assert!(matches!(timeout, CommandOutcome::Failed(detail) if detail.contains("timed out")));

        let oversized = run_command_with_limits(
            "sh",
            &[
                "-c",
                "i=0; while [ $i -lt 200 ]; do printf a; i=$((i+1)); done",
            ],
            Duration::from_secs(2),
            100,
        );
        assert!(
            matches!(oversized, CommandOutcome::Failed(detail) if detail.contains("exceeded limit"))
        );
    }

    fn base64_encode_for_test(bytes: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut output = String::new();
        for chunk in bytes.chunks(3) {
            let first = chunk[0];
            let second = chunk.get(1).copied().unwrap_or(0);
            let third = chunk.get(2).copied().unwrap_or(0);
            output.push(TABLE[(first >> 2) as usize] as char);
            output.push(TABLE[(((first & 0b11) << 4) | (second >> 4)) as usize] as char);
            output.push(if chunk.len() > 1 {
                TABLE[(((second & 0b1111) << 2) | (third >> 6)) as usize] as char
            } else {
                '='
            });
            output.push(if chunk.len() > 2 {
                TABLE[(third & 0b11_1111) as usize] as char
            } else {
                '='
            });
        }
        output
    }
}
