//! 后台任务表：bash 超时转后台的最小承载（ADR-0018 M0 条目）。
//! 表内保留 Child 与输出管道，转后台不杀进程；状态查询是只读动作。

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Read;
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use crate::tools::{Tool, ToolAction, ToolContext, ToolError, ToolErrorKind};

struct BackgroundTask {
    command: String,
    child: Child,
    stdout: OutputBuffer,
    stderr: OutputBuffer,
    /// 退出事件已发过（audit-event-stream）：exited 只在 running→exited 边沿发一次。
    exit_event_emitted: bool,
}

#[derive(Clone)]
pub(crate) struct OutputBuffer {
    bytes: Arc<Mutex<Vec<u8>>>,
    finished: Arc<AtomicBool>,
}

impl OutputBuffer {
    fn new(finished: bool) -> Self {
        Self {
            bytes: Arc::new(Mutex::new(Vec::new())),
            finished: Arc::new(AtomicBool::new(finished)),
        }
    }

    pub(crate) fn snapshot(&self) -> Vec<u8> {
        match self.bytes.lock() {
            Ok(bytes) => bytes.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    pub(crate) fn wait_finished(&self, timeout: std::time::Duration) {
        let deadline = std::time::Instant::now() + timeout;
        while !self.finished.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

/// 立即持续排空子进程管道，避免子进程因管道写满而无法退出。
pub(crate) fn start_output_readers(
    child: &mut Child,
) -> Result<(OutputBuffer, OutputBuffer), ToolError> {
    let stdout = child
        .stdout
        .take()
        .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>);
    let stderr = child
        .stderr
        .take()
        .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>);
    let stdout_buffer = OutputBuffer::new(stdout.is_none());
    let stderr_buffer = OutputBuffer::new(stderr.is_none());
    let stdout_result = start_output_reader(stdout, stdout_buffer.clone());
    let stderr_result = start_output_reader(stderr, stderr_buffer.clone());
    if stdout_result.is_err() || stderr_result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return Err(ToolError::new(ToolErrorKind::Io));
    }
    Ok((stdout_buffer, stderr_buffer))
}

fn start_output_reader(
    pipe: Option<Box<dyn Read + Send>>,
    output: OutputBuffer,
) -> std::io::Result<()> {
    let Some(mut pipe) = pipe else {
        output.finished.store(true, Ordering::Release);
        return Ok(());
    };
    let finished = Arc::clone(&output.finished);
    std::thread::Builder::new()
        .name("dilu-command-output".to_owned())
        .spawn(move || {
            let mut chunk = [0_u8; 8192];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(count) => match output.bytes.lock() {
                        Ok(mut bytes) => bytes.extend_from_slice(&chunk[..count]),
                        Err(_) => break,
                    },
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            finished.store(true, Ordering::Release);
        })?;
    Ok(())
}

/// 委托型后台任务记录（收敛E 统一表）：delegate 后台任务与 bash 后台
/// 同表同 id 空间，background_status 统一展示；只存 prompt 摘要（与审计
/// 同口径），完成时落摘要文本。
struct DelegateTask {
    /// 委托 prompt 摘要（digest_prefix 口径，不落原文）。
    prompt_digest: String,
    done: bool,
    summary: Option<String>,
}

/// 生命周期事件回调类型（D4 发射缝）：回调而非持总线，避免表 → 总线 → 订阅者持表的 Arc 环。
type LifecycleSink = Arc<dyn Fn(&crate::events::LifecycleEvent) + Send + Sync>;

#[derive(Clone, Default)]
pub struct BackgroundTaskTable {
    tasks: Arc<Mutex<BTreeMap<u64, BackgroundTask>>>,
    /// 委托型任务段（收敛E）：与 bash 任务共用同一 id 序列与展示面。
    delegate_tasks: Arc<Mutex<BTreeMap<u64, DelegateTask>>>,
    next_id: Arc<Mutex<u64>>,
    /// 生命周期事件发射缝（audit-event-stream D4）；None = 不发射（测试构造）。
    event_sink: Arc<Mutex<Option<LifecycleSink>>>,
}

impl BackgroundTaskTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// 接入事件发射缝（audit-event-stream）：转后台与退出都发 background_task_*。
    pub fn with_event_sink(
        self,
        sink: Arc<dyn Fn(&crate::events::LifecycleEvent) + Send + Sync>,
    ) -> Self {
        *self.event_sink.lock().unwrap_or_else(|p| p.into_inner()) = Some(sink);
        self
    }

    /// 发射生命周期事件（缝未接时零行为；发射失败不影响任务状态）。
    fn emit_lifecycle(&self, event: crate::events::LifecycleEvent) {
        let sink = self.event_sink.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(sink) = sink.as_ref() {
            sink(&event);
        }
    }

    /// 转后台：登记进程，返回任务标识。进程不杀，后台读线程持续排空输出管道。
    pub fn insert(&self, command: String, mut child: Child) -> Result<u64, ToolError> {
        let (stdout, stderr) = start_output_readers(&mut child)?;
        self.insert_with_output(command, child, stdout, stderr)
    }

    pub(crate) fn insert_with_output(
        &self,
        command: String,
        child: Child,
        stdout: OutputBuffer,
        stderr: OutputBuffer,
    ) -> Result<u64, ToolError> {
        let mut next_id = self
            .next_id
            .lock()
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        *next_id += 1;
        let id = *next_id;
        self.tasks
            .lock()
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?
            .insert(
                id,
                BackgroundTask {
                    command: command.clone(),
                    child,
                    stdout,
                    stderr,
                    exit_event_emitted: false,
                },
            );
        // started 事件携带命令摘要（spec Req3）；原文不留，只落 digest。先取摘要再
        // 把 command 移进任务表。
        let started_digest = Some(crate::events::digest_prefix(&command));
        self.emit_lifecycle(crate::events::LifecycleEvent::background_task(
            id,
            None,
            started_digest,
        ));
        Ok(id)
    }

    /// 登记委托型后台任务（收敛E）：启动即入表（running），返回任务 id；
    /// background_status 与 bash 任务同面可见。只落 prompt 摘要。
    pub fn insert_delegate(&self, prompt_digest: String) -> Result<u64, ToolError> {
        let id = {
            let mut next_id = self
                .next_id
                .lock()
                .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
            *next_id += 1;
            *next_id
        };
        self.delegate_tasks
            .lock()
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?
            .insert(
                id,
                DelegateTask {
                    prompt_digest: prompt_digest.clone(),
                    done: false,
                    summary: None,
                },
            );
        self.emit_lifecycle(crate::events::LifecycleEvent::background_task(
            id,
            None,
            Some(prompt_digest),
        ));
        Ok(id)
    }

    /// 委托任务完成落账（收敛E）：摘要进表，background_status 可查；
    /// 事件缝按 exited 边沿发一次（exit_code None = 委托无退出码语义）。
    pub fn complete_delegate(&self, id: u64, summary: String) {
        let digest = {
            let mut tasks = match self.delegate_tasks.lock() {
                Ok(tasks) => tasks,
                Err(poisoned) => poisoned.into_inner(),
            };
            match tasks.get_mut(&id) {
                Some(task) => {
                    task.done = true;
                    task.summary = Some(summary);
                    task.prompt_digest.clone()
                }
                None => return,
            }
        };
        self.emit_lifecycle(crate::events::LifecycleEvent::background_task(
            id,
            None,
            Some(digest),
        ));
    }

    /// 收割一个任务：try_wait 试等待；输出由独立读线程持续写入共享缓冲区。
    /// 运行中返回 None。
    fn reap(task: &mut BackgroundTask) -> Option<Option<i32>> {
        match task.child.try_wait() {
            Ok(Some(status)) => Some(status.code()),
            Ok(None) => None,
            //  waited 进程已不可等待：视为已退出且无退出码
            Err(_) => Some(None),
        }
    }

    pub(crate) fn output_snapshot(output: &OutputBuffer) -> Vec<u8> {
        output.snapshot()
    }

    /// 单任务状态：运行中只给 running 与命令；已退出附 exit_code 与输出。
    /// 委托型任务同面查询（收敛E）：running 只给摘要，完成附 summary。
    pub fn status(&self, id: u64) -> Option<Value> {
        if let Ok(threads) = self.delegate_tasks.lock()
            && let Some(task) = threads.get(&id)
        {
            return Some(match task.done {
                false => json!({
                    "task_id": id,
                    "command": task.prompt_digest,
                    "kind": "delegate",
                    "running": true,
                }),
                true => json!({
                    "task_id": id,
                    "command": task.prompt_digest,
                    "kind": "delegate",
                    "running": false,
                    "summary": task.summary,
                }),
            });
        }
        let (result, event) = {
            let mut tasks = self.tasks.lock().ok()?;
            let task = tasks.get_mut(&id)?;
            let command = task.command.clone();
            match Self::reap(task) {
                Some(exit_code) => {
                    // 退出边沿只发一次：reap 可重复收割（try_wait 幂等），但 exited 事件
                    // 仅在 running→exited 首次确认时发。
                    let event = if !task.exit_event_emitted {
                        task.exit_event_emitted = true;
                        Some(crate::events::LifecycleEvent::background_task(
                            id, exit_code, None,
                        ))
                    } else {
                        None
                    };
                    (
                        Some(json!({
                            "task_id": id,
                            "command": command,
                            "running": false,
                            "exit_code": exit_code,
                            "stdout": String::from_utf8_lossy(&Self::output_snapshot(&task.stdout)),
                            "stderr": String::from_utf8_lossy(&Self::output_snapshot(&task.stderr)),
                        })),
                        event,
                    )
                }
                None => (
                    Some(json!({
                        "task_id": id,
                        "command": command,
                        "running": true,
                    })),
                    None,
                ),
            }
        };
        if let Some(event) = event {
            self.emit_lifecycle(event);
        }
        result
    }

    /// 全任务列表：顺带收割；新观测到退出同样发 exited 事件（与 status 同边沿）。
    /// 委托型任务段一并列出（收敛E 统一展示面）。
    pub fn list(&self) -> Value {
        let mut items = Vec::new();
        if let Ok(threads) = self.delegate_tasks.lock() {
            for (id, task) in threads.iter() {
                items.push(json!({
                    "task_id": id,
                    "command": task.prompt_digest,
                    "kind": "delegate",
                    "running": !task.done,
                }));
            }
        }
        let mut tasks = match self.tasks.lock() {
            Ok(tasks) => tasks,
            Err(_) => return Value::Array(items),
        };
        let mut events = Vec::new();
        for (id, task) in tasks.iter_mut() {
            let reaped = Self::reap(task);
            let running = reaped.is_none();
            // 收割发现退出：与 status 同一「首认边沿」发 exited（幂等）。
            if let Some(exit_code) = reaped.filter(|_| !task.exit_event_emitted) {
                task.exit_event_emitted = true;
                events.push(crate::events::LifecycleEvent::background_task(
                    *id, exit_code, None,
                ));
            }
            items.push(json!({
                "task_id": id,
                "command": task.command,
                "running": running,
            }));
        }
        drop(tasks);
        for event in events {
            self.emit_lifecycle(event);
        }
        Value::Array(items)
    }
}

/// 后台任务状态查询工具：Read 类动作，列出全部或按 id 查单个。
pub struct BackgroundStatusTool;

impl BackgroundStatusTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for BackgroundStatusTool {
    fn default() -> Self {
        Self::new()
    }
}

impl NativePlugin for BackgroundStatusTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "background_status",
            // 声明性元数据对齐（ADR-0027）：状态查询是 Read 类动作，
            // 声明 ReadWorkspace（旧空声明与实际能力不符）。
            permissions: &[PluginPermission::ReadWorkspace],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl Tool for BackgroundStatusTool {
    fn name(&self) -> &'static str {
        "background_status"
    }

    fn definition(&self) -> crate::ToolDefinition {
        crate::ToolDefinition {
            name: self.name().to_owned(),
            description: "List background tasks or report one task by id (read-only).".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {"task_id": {"type": "integer", "description": "Optional background task id"}},
                "required": [],
                "additionalProperties": false
            }),
        }
    }

    fn action(&self, _input: &Value, _context: &ToolContext) -> Option<ToolAction> {
        Some(crate::tools::ToolAction::ReadBackgroundTasks)
    }

    fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
        let table = context
            .background_tasks()
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
        // 动作单源（收敛B）：复用 action() 推导。
        let action = self
            .action(input, context)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
        context.read_authorized(&action)?;
        match input.get("task_id").and_then(Value::as_u64) {
            Some(id) => table
                .status(id)
                .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput)),
            None => Ok(table.list()),
        }
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used))] // 测试代码 crate 内放行（项目规范）
mod background_audit_tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    /// 生命周期事件（audit-event-stream）：转后台发 started、退出查一发 exited、
    /// 重复收割不再发（幂等）；缝未接零行为。
    #[test]
    fn lifecycle_events_fire_on_insert_and_exit_edge() {
        let table = BackgroundTaskTable::new();
        let events: Arc<StdMutex<Vec<String>>> = Arc::new(StdMutex::new(Vec::new()));
        let sink_events = events.clone();
        let table = table.with_event_sink(Arc::new(move |event| {
            sink_events
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(event.kind.as_str().to_owned());
        }));

        let child = std::process::Command::new("true")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let id = table.insert("true".to_owned(), child).unwrap();
        // 首查可能赶在进程退出前（try_wait = None）：轮询到收割到退出码为止；
        // 后续重复查不再发（幂等）。
        for _ in 0..50 {
            let status = table.status(id).unwrap();
            if status["running"] == false {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let _ = table.status(id).unwrap();

        let kinds = events.lock().unwrap_or_else(|p| p.into_inner()).clone();
        assert_eq!(
            kinds,
            vec!["background_task_started", "background_task_exited"]
        );
    }

    #[test]
    fn silent_without_event_sink() {
        let table = BackgroundTaskTable::new();
        let child = std::process::Command::new("true").spawn().unwrap();
        let id = table.insert("true".to_owned(), child).unwrap();
        let _ = table.status(id).unwrap();
        // 不 panic 即通过（无缝时零发射）
    }
}
