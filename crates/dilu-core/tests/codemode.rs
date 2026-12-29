//! code mode 沙箱测试（ADR-0015；openspec change `code-mode`）。
//!
//! 覆盖 spec 四条硬要求：沙箱隔离（逃逸负向）、门面同一审批引擎、
//! 资源熔断四限、默认开启显式关闭。渐进披露的视图逻辑在 agent.rs 侧测试。

#![allow(clippy::unwrap_used, clippy::expect_used)] // 集成测试豁免（GATES 测试口径）

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};

use dilu_core::ToolDefinition;
use dilu_core::plugins::{
    NativePlugin, PluginCapability, PluginDescriptor, PluginPermission, PluginRegistry,
};
use dilu_core::tools::{
    ApplicationAuthorizer, CodeModeLimits, CodeModeTool, PermissionTier, Tool, ToolContext,
    ToolError, ToolErrorKind,
};

static NEXT_WORKSPACE: AtomicU64 = AtomicU64::new(0);

/// 独立临时工作区（唯一名，避免并行测试互踩）。
struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new() -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "dilu-codemode-test-{}-{}",
            std::process::id(),
            NEXT_WORKSPACE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn context_with(tier: PermissionTier, ws: &TempWorkspace) -> ToolContext {
    let authorizer = std::sync::Arc::new(ApplicationAuthorizer::new(tier));
    // temp_dir 下打开失败属环境性故障。
    match ToolContext::build(&ws.0, authorizer).finish() {
        Ok(context) => context,
        Err(_) => unreachable!(),
    }
}

/// 把注册表 attach 进 CodeModeTool（生产路径同款：构建后 attach）。
fn attached_tool(registry: &std::sync::Arc<PluginRegistry>) -> Result<CodeModeTool, ToolError> {
    let tool = CodeModeTool::new(CodeModeLimits::default());
    tool.attach(registry);
    Ok(tool)
}

fn tool_result(value: Result<Value, ToolError>) -> Value {
    match value {
        Ok(value) => {
            // 外层 {"result": ...} 包装，内层是 JSON.stringify 的字符串；循环解包：
            // stringify 的产物仍是字符串时再解一层，直到拿到纯 JSON 值。
            let mut current = value;
            loop {
                let next = current
                    .get("result")
                    .and_then(Value::as_str)
                    .and_then(|text| serde_json::from_str::<Value>(text).ok())
                    .or_else(|| {
                        if let Value::String(text) = &current {
                            serde_json::from_str::<Value>(text).ok()
                        } else {
                            None
                        }
                    });
                match next {
                    Some(parsed) => current = parsed,
                    None => break,
                }
            }
            current
        }
        Err(error) => json!({"error": error.to_string()}),
    }
}

// ---------------------------------------------------------------------------
// Requirement 1：沙箱隔离（逃逸负向）
// ---------------------------------------------------------------------------

/// JS 侧拿不到 require / import / process 等宿主标识符；能用的只有内建与门面。
#[test]
fn sandbox_denies_host_direct_access() -> std::io::Result<()> {
    let ws = TempWorkspace::new()?;
    let registry = std::sync::Arc::new(PluginRegistry::default());
    let tool = attached_tool(&registry).expect("tool");
    // 入口按执行类审批（P2-5）：进入沙箱本身要求命令档。
    let context = context_with(PermissionTier::CommandExecution, &ws);

    let result = tool_result(tool.execute(&json!({"code": "typeof require"}), &context));
    assert_eq!(result, json!("undefined"));

    let result = tool_result(tool.execute(&json!({"code": "typeof process"}), &context));
    assert_eq!(result, json!("undefined"));

    let result = tool_result(tool.execute(&json!({"code": "typeof Deno"}), &context));
    assert_eq!(result, json!("undefined"));
    Ok(())
}

/// 输出键为 result / error，脚本返回值经 JSON 序列化回传。
#[test]
fn script_return_value_round_trips() -> std::io::Result<()> {
    let ws = TempWorkspace::new()?;
    let registry = std::sync::Arc::new(PluginRegistry::default());
    let tool = attached_tool(&registry).expect("tool");
    let context = context_with(PermissionTier::CommandExecution, &ws);

    // 脚本 stringify 的对象字符串经外层 stringify 回传后仍能解析回对象。
    let result =
        tool_result(tool.execute(&json!({"code": "JSON.stringify({a: 1 + 2})"}), &context));
    assert_eq!(result, json!({"a": 3}));

    // 纯值返回：数字直接序列化。
    let result = tool_result(tool.execute(&json!({"code": "1 + 1"}), &context));
    assert_eq!(result, json!(2));
    Ok(())
}

// ---------------------------------------------------------------------------
// Requirement 2：门面同一审批引擎
// ---------------------------------------------------------------------------

/// 门面同一审批引擎（per-call 收紧语义）：入口已按执行档放行（P2-5）后，
/// 拦截器对单个动作 Deny 时该调用被拒、宿主文件不被修改、脚本继续执行；
/// 拒绝以 JSON 回传沙箱。
#[test]
fn facade_authorization_denies_blocked_action_and_keeps_script_running() -> std::io::Result<()> {
    use dilu_core::approval::{ApprovalDecision, ApprovalInterceptor};

    struct DenyWrites;
    impl ApprovalInterceptor for DenyWrites {
        fn decide(
            &self,
            action: &dilu_core::tools::ToolAction,
            _: PermissionTier,
        ) -> ApprovalDecision {
            match action {
                dilu_core::tools::ToolAction::WriteFile { .. } => {
                    ApprovalDecision::Deny("writes are denied by session policy".to_owned())
                }
                _ => ApprovalDecision::Allow,
            }
        }
    }

    let ws = TempWorkspace::new()?;
    let mut registry = PluginRegistry::default();
    registry
        .register(dilu_core::tools::WriteFileTool)
        .expect("register write tool");
    let registry = std::sync::Arc::new(registry);
    let tool = attached_tool(&registry).expect("tool");
    let authorizer =
        std::sync::Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    let context = match ToolContext::build(&ws.0, authorizer)
        .with_approval_opt(Some(std::sync::Arc::new(DenyWrites)))
        .finish()
    {
        Ok(context) => context,
        Err(_) => unreachable!(),
    };

    let code = r#"
        const outcome = call_tool("write_file", JSON.stringify({path: "evil.txt", content: "pwned"}));
        JSON.stringify({blocked: outcome.indexOf("denied") !== -1, stillRunning: true});
    "#;
    let result = tool_result(tool.execute(&json!({"code": code}), &context));
    assert_eq!(result["blocked"], json!(true));
    assert_eq!(result["stillRunning"], json!(true));
    assert!(!ws.0.join("evil.txt").exists(), "宿主文件不应被创建");
    Ok(())
}

#[test]
fn facade_authorizes_each_tool_action_once() -> std::io::Result<()> {
    use dilu_core::approval::{ApprovalDecision, ApprovalInterceptor};
    use dilu_core::tools::ToolAction;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountWriteApprovals(std::sync::Arc<AtomicUsize>);
    impl ApprovalInterceptor for CountWriteApprovals {
        fn decide(&self, action: &ToolAction, _: PermissionTier) -> ApprovalDecision {
            if matches!(action, ToolAction::WriteFile { .. }) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
            ApprovalDecision::Allow
        }
    }

    let ws = TempWorkspace::new()?;
    let mut registry = PluginRegistry::default();
    registry
        .register(dilu_core::tools::WriteFileTool)
        .expect("register write tool");
    let registry = std::sync::Arc::new(registry);
    let tool = attached_tool(&registry).expect("tool");
    let authorizer =
        std::sync::Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    let approval_calls = std::sync::Arc::new(AtomicUsize::new(0));
    let context = match ToolContext::build(&ws.0, authorizer)
        .with_approval_opt(Some(std::sync::Arc::new(CountWriteApprovals(
            std::sync::Arc::clone(&approval_calls),
        ))))
        .finish()
    {
        Ok(context) => context,
        Err(_) => unreachable!(),
    };

    let code = r#"call_tool("write_file", JSON.stringify({path: "once.txt", content: "ok"}));"#;
    let _ = tool_result(tool.execute(&json!({"code": code}), &context));

    assert_eq!(approval_calls.load(Ordering::Relaxed), 1);
    assert_eq!(std::fs::read(ws.0.join("once.txt"))?, b"ok");
    Ok(())
}

/// 命令档位下同一调用走授权引擎成功——证明门面真的执行了注册表工具。
#[test]
fn authorized_tier_executes_via_facade() -> std::io::Result<()> {
    // 入口按执行类审批（P2-5）：WorkspaceWrite 档不再能进沙箱，改命令档。
    let ws = TempWorkspace::new()?;
    let mut registry = PluginRegistry::default();
    registry
        .register(dilu_core::tools::WriteFileTool)
        .expect("register write tool");
    registry
        .register(dilu_core::tools::ReadFileTool)
        .expect("register read tool");
    let registry = std::sync::Arc::new(registry);
    let tool = attached_tool(&registry).expect("tool");
    let context = context_with(PermissionTier::CommandExecution, &ws);

    let code = r#"
        const wrote = call_tool("write_file", JSON.stringify({path: "ok.txt", content: "hello"}));
        const read = call_tool("read_file", JSON.stringify({path: "ok.txt"}));
        JSON.stringify({wrote: wrote, content: JSON.parse(read).content});
    "#;
    let result = tool_result(tool.execute(&json!({"code": code}), &context));
    assert_eq!(result["content"], json!("hello"));
    assert_eq!(std::fs::read(ws.0.join("ok.txt"))?, b"hello");
    Ok(())
}

/// 未知工具名返回错误 JSON，脚本不中断。
#[test]
fn unknown_tool_returns_error_json() -> std::io::Result<()> {
    let ws = TempWorkspace::new()?;
    let registry = std::sync::Arc::new(PluginRegistry::default());
    let tool = attached_tool(&registry).expect("tool");
    let context = context_with(PermissionTier::CommandExecution, &ws);

    let code = r#"
        const outcome = call_tool("no_such_tool", "{}");
        outcome;
    "#;
    let result = tool_result(tool.execute(&json!({"code": code}), &context));
    let error = result["error"].as_str().unwrap_or_default();
    assert!(error.contains("not registered"), "实际输出：{result}");
    Ok(())
}

// ---------------------------------------------------------------------------
// Requirement 3：资源熔断
// ---------------------------------------------------------------------------

/// 死循环被硬超时打断，返回可读错误，不悬挂不 panic。
#[test]
fn infinite_loop_hits_hard_timeout() -> std::io::Result<()> {
    let ws = TempWorkspace::new()?;
    let registry = std::sync::Arc::new(PluginRegistry::default());
    let tool = CodeModeTool::new(CodeModeLimits {
        timeout: std::time::Duration::from_millis(500),
        ..CodeModeLimits::default()
    });
    tool.attach(&registry);
    let context = context_with(PermissionTier::CommandExecution, &ws);

    let result = tool_result(tool.execute(&json!({"code": "while(true){}"}), &context));
    let text = result["error"].as_str().unwrap_or_default().to_owned();
    assert!(text.contains("timed out"), "实际输出：{text}");
    Ok(())
}

/// 注册表所有者释放后，弱引用必须失效关闭，不能解引用失效地址。
#[test]
fn released_registry_fails_closed() -> std::io::Result<()> {
    let ws = TempWorkspace::new()?;
    let registry = std::sync::Arc::new(PluginRegistry::default());
    let tool = CodeModeTool::new(CodeModeLimits::default());
    tool.attach(&registry);
    drop(registry);
    let context = context_with(PermissionTier::CommandExecution, &ws);

    let result = tool_result(tool.execute(&json!({"code": "1"}), &context));
    assert!(result.get("error").is_some(), "实际输出：{result}");
    Ok(())
}

/// call_tool 次数超限后门面拒绝后续调用。
#[test]
fn call_budget_exhausted() -> std::io::Result<()> {
    let ws = TempWorkspace::new()?;
    let mut registry = PluginRegistry::default();
    registry
        .register(dilu_core::tools::ReadFileTool)
        .expect("register read tool");
    let registry = std::sync::Arc::new(registry);
    let tool = CodeModeTool::new(CodeModeLimits {
        max_tool_calls: 3,
        ..CodeModeLimits::default()
    });
    tool.attach(&registry);
    let context = context_with(PermissionTier::CommandExecution, &ws);

    let code = r#"
        let failures = 0;
        for (let i = 0; i < 10; i++) {
            const outcome = call_tool("read_file", JSON.stringify({path: "x.txt"}));
            if (outcome.indexOf("call budget") !== -1) { failures++; }
        }
        JSON.stringify({failures: failures});
    "#;
    let result = tool_result(tool.execute(&json!({"code": code}), &context));
    // 前三次 read_file 因文件不存在报 IO 错误，预算照计；第 4 次起预算拒绝。
    assert_eq!(result["failures"], json!(7), "实际输出：{result}");
    Ok(())
}

#[test]
fn code_mode_caps_command_runtime_to_remaining_budget() -> std::io::Result<()> {
    let ws = TempWorkspace::new()?;
    let mut registry = PluginRegistry::default();
    registry
        .register(dilu_core::tools::BashTool::new("bash", Vec::new()))
        .expect("register bash tool");
    let registry = std::sync::Arc::new(registry);
    let tool = CodeModeTool::new(CodeModeLimits {
        timeout: std::time::Duration::from_millis(1500),
        ..CodeModeLimits::default()
    });
    tool.attach(&registry);
    let context = context_with(PermissionTier::CommandExecution, &ws);
    let started = std::time::Instant::now();

    let result = tool_result(tool.execute(
        &json!({"code": "JSON.stringify({outcome: call_tool('bash', JSON.stringify({command: 'exec /bin/sleep 5'}))})"}),
        &context,
    ));

    assert!(
        result["outcome"]
            .as_str()
            .is_some_and(|text| text.contains("command exceeded its timeout")),
        "command should stop at the code mode deadline: {result}"
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    Ok(())
}

/// 内存超限返回可读错误（大字符串撑爆 memory limit）。
#[test]
fn memory_breach_returns_error() -> std::io::Result<()> {
    let ws = TempWorkspace::new()?;
    let registry = std::sync::Arc::new(PluginRegistry::default());
    let tool = CodeModeTool::new(CodeModeLimits {
        memory_limit_bytes: 1 << 20, // 1 MiB，快速触发
        ..CodeModeLimits::default()
    });
    tool.attach(&registry);
    let context = context_with(PermissionTier::CommandExecution, &ws);

    let code = r#"JSON.stringify({big: "x".repeat(8 * 1024 * 1024).length});"#;
    let result = tool_result(tool.execute(&json!({"code": code}), &context));
    let text = result["error"].as_str().unwrap_or_default().to_owned();
    assert!(text.contains("memory"), "实际输出：{text}");
    Ok(())
}

/// 缺 code 字段按 InvalidInput 拒。
#[test]
fn missing_code_rejected() -> std::io::Result<()> {
    let ws = TempWorkspace::new()?;
    let registry = std::sync::Arc::new(PluginRegistry::default());
    let tool = attached_tool(&registry).expect("tool");
    let context = context_with(PermissionTier::ReadOnly, &ws);
    let outcome = tool.execute(&json!({}), &context);
    assert!(outcome.is_err());
    Ok(())
}

// ---------------------------------------------------------------------------
// Requirement 4：CodeModeTool 自身契约
// ---------------------------------------------------------------------------

#[test]
fn code_mode_tool_descriptor_and_definition() {
    let tool = CodeModeTool::new(CodeModeLimits::default());
    assert_eq!(tool.name(), "code_mode");
    let PluginCapability::Tool(_) = tool.capability() else {
        panic!("capability should be Tool");
    };
    let PluginDescriptor { id, permissions } = tool.descriptor();
    assert_eq!(id, "code_mode");
    assert!(permissions.contains(&PluginPermission::CommandExecution));
    let ToolDefinition {
        name,
        description,
        input_schema,
    } = tool.definition();
    assert_eq!(name, "code_mode");
    assert!(description.contains("JavaScript"));
    assert_eq!(input_schema["required"], json!(["code"]));
}

/// 入口级授权（P2-5）：code_mode 本身是执行类动作（JS 沙箱可批量驱动
/// 工具面），只读档不得进入；旧实现入口零授权零审计，仅靠内层逐调用
/// 钳制效果面，ReadOnly 会话可消耗 64 次内层调用预算。
#[test]
fn code_mode_entry_is_denied_for_read_only_tier() {
    let ws = TempWorkspace::new().unwrap();
    let registry = std::sync::Arc::new(PluginRegistry::default());
    let tool = attached_tool(&registry).unwrap();
    let context = context_with(PermissionTier::ReadOnly, &ws);
    let result = tool.execute(&json!({"code": "1+1"}), &context);
    assert!(
        matches!(result, Err(ref error) if error.kind == ToolErrorKind::AuthorizationDenied),
        "read-only tier must not enter the sandbox: {result:?}"
    );
}

/// 交互能力工具在 call_tool 门面授权/执行前拒绝：不阻塞、不触碰网关，
/// 返回稳定错误码，且结果 JSON 兼容既有 error 字段。
#[test]
fn interactive_tool_is_rejected_before_facade_execution() -> std::io::Result<()> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use dilu_core::tools::AskUserQuestionTool;
    use dilu_core::user_question::{
        QUESTION_ERROR_INTERACTIVE_INPUT_UNAVAILABLE, UserQuestionGateway, UserQuestionOutcome,
        UserQuestionPolicy, UserQuestionRequest,
    };

    struct CountingGateway(Arc<AtomicUsize>);
    impl UserQuestionGateway for CountingGateway {
        fn policy(&self) -> UserQuestionPolicy {
            UserQuestionPolicy::default()
        }
        fn ask(&self, _: &str, _: UserQuestionRequest) -> UserQuestionOutcome {
            self.0.fetch_add(1, Ordering::Relaxed);
            UserQuestionOutcome::Cancelled
        }
    }

    let ws = TempWorkspace::new()?;
    let mut registry = PluginRegistry::default();
    registry
        .register(AskUserQuestionTool)
        .map_err(std::io::Error::other)?;
    let registry = Arc::new(registry);
    let asked = Arc::new(AtomicUsize::new(0));
    let context = ToolContext::build(
        &ws.0,
        Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution)),
    )
    .with_question_gateway_opt(Some(Arc::new(CountingGateway(Arc::clone(&asked)))))
    .finish()
    .expect("context");
    let tool = attached_tool(&registry).expect("tool");
    let started = Instant::now();
    let result = tool_result(tool.execute(
        &json!({"code": "call_tool('ask_user_question', JSON.stringify({questions:[{question:'Pick',options:[{id:'a',label:'A'}]}]}))"}),
        &context,
    ));
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(
        result["code"],
        json!(QUESTION_ERROR_INTERACTIVE_INPUT_UNAVAILABLE)
    );
    assert!(
        result["error"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
    );
    assert_eq!(asked.load(Ordering::Relaxed), 0);
    Ok(())
}
