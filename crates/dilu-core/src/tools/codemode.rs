//! Code mode：QuickJS 沙箱内批量调用工具（ADR-0015；openspec change `code-mode`）。
//!
//! 设计要点（spec 对应）：
//! - 沙箱隔离：JS 只见纯内建 + 门面 `call_tool(name, args_json)`，无 require/import/宿主直达；
//! - 门面同一审批引擎：每次 call_tool 走注册表查找 + `run_authorized`，权限只随
//!   ToolContext 继承（只减不增）；调用次数受 `max_tool_calls` 熔断；
//! - 资源熔断：内存上限、栈上限、硬超时（interrupt handler）、调用次数上限；
//!   任一触达都以可读错误收场，不 panic 不悬挂。
//!
//! 执行模型：execute 全程同步，JS 回调不会逃逸出当前栈帧；注册表与 ToolContext
//! 借用在帧内有效，thread-local 状态执行完即清理（不跨 await / 线程）。

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rquickjs::context::intrinsic;
use rquickjs::{Context, Runtime};
use serde_json::{Value, json};

use crate::ToolDefinition;
use crate::plugins::{
    NativePlugin, PluginCapability, PluginDescriptor, PluginPermission, PluginRegistry,
};
use crate::tools::{Tool, ToolAction, ToolContext, ToolError, ToolErrorKind};

/// 熔断四限（spec Requirement 3）。
#[derive(Clone, Debug)]
pub struct CodeModeLimits {
    /// 每次执行的硬超时（interrupt handler 周期性触发）。
    pub timeout: Duration,
    /// 单次执行 JS 堆内存上限（字节）。
    pub memory_limit_bytes: usize,
    /// JS 栈上限（字节）。
    pub stack_limit_bytes: usize,
    /// 单次执行内 call_tool 总次数上限。
    pub max_tool_calls: usize,
}

impl Default for CodeModeLimits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
            memory_limit_bytes: 32 << 20, // 32 MiB
            stack_limit_bytes: 256 << 10, // 256 KiB
            max_tool_calls: 64,
        }
    }
}

/// 沙箱执行帧内可借用的宿主资源（注册表 + 当前 ToolContext）。
struct HostFrame {
    registry: Option<Arc<SharedRegistry>>,
    context: Option<*const ToolContext<'static>>,
}

thread_local! {
    /// execute 同步帧内有效；帧结束即清空（CallFrame guard 保证）。
    static HOST_FRAME: RefCell<HostFrame> = const { RefCell::new(HostFrame { registry: None, context: None }) };
}

/// 帧守卫：drop 时清空 thread-local，回调状态不外泄。
struct FrameGuard;

impl Drop for FrameGuard {
    fn drop(&mut self) {
        HOST_FRAME.with(|slot| {
            *slot.borrow_mut() = HostFrame {
                registry: None,
                context: None,
            };
        });
    }
}

/// CodeModeTool：注册为普通工具（`code_mode`），执行即在 QuickJS 沙箱里跑 JS。
pub struct CodeModeTool {
    limits: CodeModeLimits,
    /// 构建后由宿主（build_registry / 测试）attach；execute 时移入帧。
    registry: Mutex<Option<Arc<SharedRegistry>>>,
}

impl CodeModeTool {
    pub fn new(limits: CodeModeLimits) -> Self {
        Self {
            limits,
            registry: Mutex::new(None),
        }
    }

    /// 宿主组装完成后注入注册表；工具执行经由它查工具与授权。
    pub fn attach(&self, registry: &PluginRegistry) {
        if let Ok(mut slot) = self.registry.lock() {
            *slot = Some(shared_registry(registry));
        }
    }

    fn run_sandbox(&self, code: &str, context: &ToolContext<'_>) -> Result<Value, ToolError> {
        let registry = self
            .registry
            .lock()
            .map_err(|_| ToolError::new(ToolErrorKind::InvalidInput))?
            .clone();
        let Some(registry) = registry else {
            // 未 attach 注册表：宿主组装遗漏属配置错误，fail closed。
            return Err(ToolError::new(ToolErrorKind::InvalidInput));
        };
        // SAFETY: 同一次 execute 同步帧内有效；FrameGuard 在帧尾清空。
        let static_ptr: *const ToolContext<'_> = context;
        let static_ptr: *const ToolContext<'static> = unsafe {
            std::mem::transmute::<*const ToolContext<'_>, *const ToolContext<'static>>(static_ptr)
        };
        HOST_FRAME.with(|slot| {
            slot.borrow_mut().registry = Some(registry);
            slot.borrow_mut().context = Some(static_ptr);
        });
        let _guard = FrameGuard;

        let runtime = Runtime::new().map_err(|_| ToolError::new(ToolErrorKind::InvalidInput))?;
        // rquickjs 0.15：这两个 setter 无返回值（内部直接生效）。
        runtime.set_memory_limit(self.limits.memory_limit_bytes);
        runtime.set_max_stack_size(self.limits.stack_limit_bytes);

        // 硬超时：interrupt handler 由 runtime 周期性查询；到点即中断执行。
        // 硬超时：interrupt handler 由 runtime 周期性查询；到点即中断执行。
        // 注意 handler 只在 JS 执行间隙被查询：call_tool 阻塞在宿主 Rust 侧时
        // 由门面入口的 deadline 比对补齐墙钟语义（design D4）。
        let deadline = Instant::now() + self.limits.timeout;
        // rquickjs 0.15：handler 返回 true 表示中断执行。
        runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));

        // 调用预算：门面回调共享计数（Mutex：回调与主 eval 同线程但闭包要 Fn）。
        let calls_used = Arc::new(Mutex::new(0_usize));
        // 帧内限值直接捕获，不读进程级静态（避免跨用例互踩）。
        let frame_limit = self.limits.max_tool_calls;
        let frame_deadline = deadline;

        // 最小内建面（design D1：内建越少逃逸面越小）：eval + JSON + MapSet +
        // TypedArrays。不用 Context::full（Date/Proxy/WeakRef 等无谓扩面）。
        let context = Context::builder()
            .with::<intrinsic::Eval>()
            .with::<intrinsic::Json>()
            .with::<intrinsic::MapSet>()
            .with::<intrinsic::TypedArrays>()
            .build(&runtime)
            .map_err(|_| ToolError::new(ToolErrorKind::InvalidInput))?;
        let serialized: Option<String> = context
            .with(|ctx| -> Result<Option<String>, rquickjs::Error> {
                // 只注入 call_tool 门面；无 console/require/process 等宿主标识符。
                let calls_used = Arc::clone(&calls_used);
                ctx.globals().set(
                    "call_tool",
                    rquickjs::Function::new(
                        ctx.clone(),
                        move |name: String, args_json: String| -> String {
                            call_tool_entry(
                                &calls_used,
                                frame_limit,
                                frame_deadline,
                                &name,
                                &args_json,
                            )
                        },
                    ),
                )?;
                let value: rquickjs::Value = ctx.eval(code)?;
                let global_json: rquickjs::Object = ctx.globals().get("JSON")?;
                let stringify: rquickjs::Function = global_json.get("stringify")?;
                let text: Option<String> = stringify.call((value,))?;
                Ok(text)
            })
            .map_err(|error| {
                // JS 异常时 QuickJS 只给笼统 Exception，取 pending exception 详情。
                let detail = context.with(|ctx| {
                    let exception = ctx.catch();
                    let message: Option<String> = exception
                        .as_string()
                        .and_then(|string| string.to_string().ok());
                    message.unwrap_or_else(|| format!("{error} :: {exception:?}"))
                });
                sandbox_error(&detail)
            })?;
        // undefined 等不可序列化返回值 stringify 为 null 字面量（QuickJS 行为）。
        Ok(json!({ "result": serialized.unwrap_or_else(|| "null".to_owned()) }))
    }
}

/// 注册表共享：raw 指针只借用不拥有（PluginRegistry 未实现 Clone，浅拷 BTreeMap
/// 会双重释放）。生命周期契约：宿主保证注册表在沙箱同步执行帧内存活——生产路径
/// RuntimeBackend 持有注册表直到会话结束，execute 全程同步不跨帧。
/// shortcut: 借用契约靠调用方保证；若未来沙箱异步化/跨线程，必须 Arc 化注册表内部结构。
fn shared_registry(registry: &PluginRegistry) -> Arc<SharedRegistry> {
    Arc::new(SharedRegistry {
        ptr: registry as *const PluginRegistry,
    })
}

/// 只借用不拥有的注册表句柄（非 Send：借用不跨线程）。
struct SharedRegistry {
    ptr: *const PluginRegistry,
}

impl std::ops::Deref for SharedRegistry {
    type Target = PluginRegistry;
    fn deref(&self) -> &PluginRegistry {
        // SAFETY: 见 shared_registry 的生命周期契约（同步帧内宿主持有注册表）。
        unsafe { &*self.ptr }
    }
}

// SAFETY: ptr 指向 Arc 分配的 PluginRegistry（宿主先 Arc 化再 attach，见 runtime.rs
// 回填顺序），地址在 Arc 持有期内稳定；Tool: Send+Sync 约束下沙箱只在同步 execute
// 帧内解引用，注册表只读并发访问安全。
unsafe impl Send for SharedRegistry {}
// SAFETY: 同上；&SharedRegistry 跨线程共享仅暴露只读 deref，无内部可变状态。
unsafe impl Sync for SharedRegistry {}

fn sandbox_error(text: &str) -> ToolError {
    if text.contains("interrupted") {
        return ToolError::new(ToolErrorKind::InvalidInput)
            .with_message("execution timed out".to_owned());
    }
    if text.contains("out of memory") {
        return ToolError::new(ToolErrorKind::InvalidInput)
            .with_message("execution exceeded memory limit".to_owned());
    }
    ToolError::new(ToolErrorKind::InvalidInput).with_message(text.to_owned())
}

/// 门面入口：预算 → 查注册表 → 构造动作 → run_authorized 同一审批引擎。
fn call_tool_entry(
    calls_used: &Arc<Mutex<usize>>,
    limit: usize,
    deadline: Instant,
    name: &str,
    args_json: &str,
) -> String {
    // 墙钟硬超时：宿主侧阻塞（如 bash 前台）时 interrupt handler 查不到，
    // 由门面入口兜底比对（design D4：超时含 call_tool 的 Rust 执行时间）。
    if Instant::now() >= deadline {
        return r#"{"error":"execution timed out"}"#.to_owned();
    }
    // 预算熔断：超限后一律拒绝（spec Requirement 3）。
    {
        let mut used = match calls_used.lock() {
            Ok(used) => used,
            Err(_) => return r#"{"error":"call budget state unavailable"}"#.to_owned(),
        };
        if *used >= limit {
            return format!("{{\"error\":\"call budget exhausted ({used}/{limit})\"}}");
        }
        *used += 1;
    }

    let registry = HOST_FRAME.with(|slot| slot.borrow().registry.clone());
    let Some(registry) = registry else {
        return r#"{"error":"authorization context unavailable"}"#.to_owned();
    };
    let Some(PluginCapability::Tool(tool)) = registry.get(name) else {
        return format!("{{\"error\":\"tool is not registered: {name}\"}}");
    };

    let args: Value = match serde_json::from_str(args_json) {
        Ok(value) => value,
        Err(error) => return format!("{{\"error\":\"invalid args JSON: {error}\"}}"),
    };

    // SAFETY: 指针由 execute 帧写入，FrameGuard 保证帧存活至本次回调返回。
    let context_ptr = HOST_FRAME.with(|slot| slot.borrow().context);
    let Some(context_ptr) = context_ptr else {
        return r#"{"error":"authorization context unavailable"}"#.to_owned();
    };
    let context: &ToolContext<'_> = unsafe { &*context_ptr };

    let Some(action) = action_for(name, &args, context) else {
        return format!("{{\"error\":\"cannot authorize tool: {name}\"}}");
    };

    // 同一审批引擎：借用帧内 ToolContext 走 run_authorized。
    match context.run_authorized(&action, || tool.execute(&args, context)) {
        Ok(value) => value.to_string(),
        Err(error) => format!("{{\"error\":\"{error}\"}}"),
    }
}

/// 工具名 → 授权动作映射（与各工具 execute 内部一致，供门面预授权）。
/// bash 工作区固定取 context.workspace_path()（与 BashTool 真实执行一致，
/// 不信攻击者可控的 args.workspace——授权面与执行面必须同源）。
fn action_for(name: &str, args: &Value, context: &ToolContext<'_>) -> Option<ToolAction> {
    let path = |key: &str| args.get(key).and_then(Value::as_str).map(PathBuf::from);
    match name {
        "read_file" => Some(ToolAction::ReadFile {
            path: path("path")?,
        }),
        "write_file" => Some(ToolAction::WriteFile {
            path: path("path")?,
        }),
        "edit_file" => Some(ToolAction::EditFile {
            path: path("path")?,
        }),
        "bash" => Some(ToolAction::RunCommand {
            command: args.get("command")?.as_str()?.to_owned(),
            workspace: context.workspace_path().to_path_buf(),
        }),
        "search_files" => Some(ToolAction::SearchFiles {
            query: args.get("query")?.as_str()?.to_owned(),
        }),
        "web_search" => Some(ToolAction::WebSearch {
            query: args.get("query")?.as_str()?.to_owned(),
        }),
        _ => None,
    }
}

impl NativePlugin for CodeModeTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "code_mode",
            permissions: &[PluginPermission::CommandExecution],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl Tool for CodeModeTool {
    fn name(&self) -> &'static str {
        "code_mode"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: "Run a JavaScript snippet in a QuickJS sandbox; call tools in batch via call_tool(name, args_json).".to_owned(),
            input_schema: json!({
                "type": "object",
                "required": ["code"],
                "properties": {
                    "code": {"type": "string", "description": "JavaScript source; only JSON builtins and call_tool are available."}
                }
            }),
        }
    }

    fn execute(&self, input: &Value, context: &ToolContext<'_>) -> Result<Value, ToolError> {
        let code = input
            .get("code")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?
            .to_owned();
        // 沙箱本身无能力：一切实际效果都经 call_tool 门面逐调用走 run_authorized；
        // 入口不重复判定（各工具内部授权是唯一判定面，非冗余——勿当冗余删除）。
        self.run_sandbox(&code, context)
    }

    fn as_code_mode_tool(&self) -> Option<&CodeModeTool> {
        Some(self)
    }
}
