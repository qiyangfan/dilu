//! std::fs 原子替换单一实现（收敛G）。
//!
//! 「原子写」此前在 std::fs 世界只有 approval 缓存一处手写循环（hooks.lock
//! 裸写无原子性）；本模块收敛 std::fs 世界（工作区外状态文件）。工作区内
//! 的 cap-std 能力句柄版单点在 tools::file::atomic_write（hooks.lock 首录
//! 2026-12-27 起改走它）——`Dir` 与路径语义不同，不假同构合并，两个单点
//! 在各自世界互为唯一。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// 原子替换：临时文件独占创建（16 次重试）→ 写入 + fsync → rename 就位。
/// 任何失败都清理临时文件且不动现有目标；`preserve_permissions` 为 true 时
/// 目标已存在则继承其权限位（更新语义），新建文件回落 umask。
pub(crate) fn atomic_replace(
    target: &Path,
    content: &[u8],
    preserve_permissions: bool,
    temp_prefix: &str,
) -> std::io::Result<()> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let existing_metadata = std::fs::symlink_metadata(target).ok();
    let mut temporary_path = None::<PathBuf>;
    let mut temporary_file = None::<std::fs::File>;
    for _ in 0..16 {
        let name = parent.join(format!(
            "{temp_prefix}-{}-{}.tmp",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&name)
        {
            Ok(file) => {
                temporary_path = Some(name);
                temporary_file = Some(file);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    let Some(path) = temporary_path else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "temporary file collision",
        ));
    };
    // 独占创建成功后 file 必然在位（上方 break 前已赋值）；取不到属编译期
    // 不变量被破坏，fail closed 报错而非 panic。
    let Some(mut file) = temporary_file else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "temporary file collision",
        ));
    };
    let result = (|| {
        file.write_all(content)?;
        file.flush()?;
        // 更新语义继承既有权限位（在写后设置，避免临时窗口带宽权限）。
        if preserve_permissions
            && let Some(metadata) = existing_metadata.as_ref()
            && metadata.is_file()
            && !metadata.file_type().is_symlink()
        {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let permissions = std::fs::Permissions::from_mode(metadata.permissions().mode());
                file.set_permissions(permissions)?;
            }
        }
        file.sync_all()
    })();
    drop(file);
    if let Err(error) = result {
        let _ = std::fs::remove_file(&path);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&path, target) {
        let _ = std::fs::remove_file(&path);
        return Err(error);
    }
    Ok(())
}
