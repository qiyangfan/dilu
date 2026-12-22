//! 后台任务表：bash 超时转后台的最小承载（ADR-0018 M0 条目）。
//! 表内保留 Child 与输出管道，转后台不杀进程；状态查询是只读动作。

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Read;
use std::process::Child;
use std::sync::{Arc, Mutex};

use crate::plugins::{NativePlugin, PluginCapability, PluginDescriptor};
use crate::tools::{Tool, ToolContext, ToolError, ToolErrorKind};

struct BackgroundTask {
    command: String,
    child: Child,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

#[derive(Clone, Default)]
pub struct BackgroundTaskTable {
    tasks: Arc<Mutex<BTreeMap<u64, BackgroundTask>>>,
    next_id: Arc<Mutex<u64>>,
}

impl BackgroundTaskTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// 转后台：登记进程，返回任务标识。进程不杀，管道归表所有；运行中不读管道（阻塞）。
    pub fn insert(&self, command: String, child: Child) -> Result<u64, ToolError> {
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
                    command,
                    child,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                },
            );
        Ok(id)
    }

    /// 收割一个任务：try_wait 试等待；已退出时把管道输出收进任务内并返回退出码。
    /// 输出存回 task，重复收割不丢（幂等）；运行中返回 None。
    fn reap(task: &mut BackgroundTask) -> Option<Option<i32>> {
        match task.child.try_wait() {
            Ok(Some(status)) => {
                if let Some(mut pipe) = task.child.stdout.take() {
                    let _ = pipe.read_to_end(&mut task.stdout);
                }
                if let Some(mut pipe) = task.child.stderr.take() {
                    let _ = pipe.read_to_end(&mut task.stderr);
                }
                Some(status.code())
            }
            Ok(None) => None,
            //  waited 进程已不可等待：视为已退出且无退出码
            Err(_) => Some(None),
        }
    }

    /// 单任务状态：运行中只给 running 与命令；已退出附 exit_code 与输出。
    pub fn status(&self, id: u64) -> Option<Value> {
        let mut tasks = self.tasks.lock().ok()?;
        let task = tasks.get_mut(&id)?;
        let command = task.command.clone();
        match Self::reap(task) {
            Some(exit_code) => Some(json!({
                "task_id": id,
                "command": command,
                "running": false,
                "exit_code": exit_code,
                "stdout": String::from_utf8_lossy(&task.stdout),
                "stderr": String::from_utf8_lossy(&task.stderr),
            })),
            None => Some(json!({
                "task_id": id,
                "command": command,
                "running": true,
            })),
        }
    }

    /// 全任务列表（不改变任何任务状态）。
    pub fn list(&self) -> Value {
        let mut tasks = match self.tasks.lock() {
            Ok(tasks) => tasks,
            Err(_) => return json!([]),
        };
        let mut items = Vec::new();
        for (id, task) in tasks.iter_mut() {
            let running = Self::reap(task).is_none();
            items.push(json!({
                "task_id": id,
                "command": task.command,
                "running": running,
            }));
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
            permissions: &[],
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

    fn execute(&self, input: &Value, context: &ToolContext<'_>) -> Result<Value, ToolError> {
        let table = context
            .background_tasks()
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
        context.read_authorized(&crate::tools::ToolAction::ReadBackgroundTasks)?;
        match input.get("task_id").and_then(Value::as_u64) {
            Some(id) => table
                .status(id)
                .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput)),
            None => Ok(table.list()),
        }
    }
}
