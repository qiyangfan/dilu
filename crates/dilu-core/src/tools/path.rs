//! 工作区路径解析单一入口（收敛C）。
//!
//! 三个解析函数语义各自真实不同，集中此处只为单一可发现入口，不做假同构
//! 合并；保留区/凭据判定只消费 `read_policy::normalized_path_segments`
//! 的归一化产物（P0-1 单源），与本模块的落盘解析分工如下：
//! - `normalize_relative_path`：相对形态归一（`./` 过滤、`..` 弹空即拒、
//!   绝对路径拒），删除/恢复等守卫前置用；
//! - `resolve_workspace_path`：逐段 canonicalize 成绝对真实路径（防符号
//!   链接别名），回收站条目定位用；
//! - `resolve_touch_target`：回滚快照的触达目标解析（存在性折算，NotFound
//!   走父目录拼装），file-pair-rollback 用。

use std::path::{Path, PathBuf};

use cap_std::fs::Dir;

use crate::tools::{ToolError, ToolErrorKind};

pub(crate) fn normalize_relative_path(path: &Path) -> Result<PathBuf, ToolError> {
    let mut components = Vec::<std::ffi::OsString>::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => components.push(part.to_owned()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if components.pop().is_none() {
                    return Err(ToolError::new(ToolErrorKind::InvalidInput));
                }
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                return Err(ToolError::new(ToolErrorKind::InvalidInput));
            }
        }
    }
    if components.is_empty() {
        return Err(ToolError::new(ToolErrorKind::InvalidInput));
    }
    Ok(components.iter().collect())
}

pub(crate) fn resolve_workspace_path(
    workspace: &Dir,
    path: &Path,
    allow_missing_tail: bool,
) -> Result<PathBuf, ToolError> {
    let normalized = normalize_relative_path(path)?;
    let mut resolved = PathBuf::new();
    let mut missing_tail = false;
    for component in normalized.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(ToolError::new(ToolErrorKind::InvalidInput));
        };
        if missing_tail {
            resolved.push(name);
            continue;
        }
        let candidate = resolved.join(name);
        match workspace.canonicalize(&candidate) {
            Ok(canonical) => resolved = canonical,
            Err(error) if allow_missing_tail && error.kind() == std::io::ErrorKind::NotFound => {
                resolved = candidate;
                missing_tail = true;
            }
            Err(_) => return Err(ToolError::new(ToolErrorKind::Io)),
        }
    }
    Ok(resolved)
}

/// 把输入路径折算成「工作区内绝对路径 + 是否已存在」：目标已存在直接
/// canonicalize；NotFound 时用父目录解析 + 文件名拼装（新建文件场景）；
/// 父目录也解析不了或其他错误退回原路径并按已存在处理（后续读取自然
/// 失败）。拿不到文件名的路径（根/尾段 `..`）返回 None 放弃捕获。
pub(crate) fn resolve_touch_target(workspace: &Dir, path: &Path) -> Option<(PathBuf, bool)> {
    match workspace.canonicalize(path) {
        Ok(resolved) => Some((resolved, true)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let file_name = path.file_name()?;
            let parent = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty());
            let parent = parent.unwrap_or_else(|| Path::new("."));
            match workspace.canonicalize(parent) {
                Ok(parent) => Some((parent.join(file_name), false)),
                Err(_) => Some((path.to_path_buf(), true)),
            }
        }
        Err(_) => Some((path.to_path_buf(), true)),
    }
}
