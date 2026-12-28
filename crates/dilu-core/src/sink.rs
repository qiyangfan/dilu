//! JSONL 落盘订阅者共享骨架（收敛F）。
//!
//! trace（诊断）与 audit（审计）的 sink 生命周期、逐行写入、丢条计数与
//! flush 纪律是同一骨架，此前各写一份靠注释对账；本模块单一实现，两者
//! 的方向性差异以策略参数表达：
//! - trace：写失败丢条并**关闭 sink**（连续失败不再刷屏）；
//! - audit：写失败丢条但**保持 sink 打开**（磁盘满可能恢复，后续事件重新尝试），
//!   失败原因走 stderr 告警。
//!
//! 锁毒化两口径一致：取回内部值继续落盘，不向会话传播（fail-open）。

use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

/// 丢条反应策略（方向性差异的唯一参数）。
pub(crate) enum DropPolicy {
    /// 写失败后关闭 sink：后续事件直接丢条计数（trace 口径）。
    CloseSink,
    /// 写失败后保持 sink 打开：后续事件重新尝试（audit 口径）。
    KeepSink,
}

pub(crate) struct JsonlSink {
    file: Mutex<Option<std::fs::File>>,
}

impl JsonlSink {
    /// 打开 JSONL 文件（append）；打开失败返回 Err（装配期失败 = 不启用）。
    pub(crate) fn open(path: &Path) -> std::io::Result<Self> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        Ok(Self {
            file: Mutex::new(Some(file)),
        })
    }

    /// 追加一行（含换行）并 flush。返回 false = 丢条（写失败或 sink 已关）。
    /// 毒化取回内部值继续，不传播。
    pub(crate) fn write_line(&self, line: &str, policy: DropPolicy) -> bool {
        let mut slot = match self.file.lock() {
            Ok(file) => file,
            Err(poisoned) => poisoned.into_inner(),
        };
        let Some(file) = slot.as_mut() else {
            return false;
        };
        let mut bytes = String::from(line);
        bytes.push('\n');
        match file.write_all(bytes.as_bytes()).and_then(|()| file.flush()) {
            Ok(()) => true,
            Err(_) => {
                if matches!(policy, DropPolicy::CloseSink) {
                    *slot = None;
                }
                false
            }
        }
    }

    /// 兜底冲刷（订阅者 Drop 时尽力而为）。
    pub(crate) fn flush(&self) {
        if let Ok(mut file) = self.file.lock()
            && let Some(file) = file.as_mut()
        {
            let _ = file.flush();
        }
    }

    /// 关闭 sink（测试注入丢条路径用）。
    #[cfg(test)]
    pub(crate) fn close(&self) {
        if let Ok(mut file) = self.file.lock() {
            *file = None;
        }
    }
}
