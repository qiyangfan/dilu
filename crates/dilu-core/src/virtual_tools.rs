//! 虚拟工具执行体（plugin_manager / tool_catalog / tool_search），从 agent.rs 拆出
//! （B2-c）。它们不进注册表：plugin_manager 是注册表操作本身，tool_catalog/search
//! 是定义面只读查询。AgentLoop 的调用点只保留一行特判，依赖经 `VirtualDeps`
//! 显式穿线，不把 AgentLoop 私有字段面外泄。

use serde_json::{Value, json};

use crate::approval::{ApprovalAuditName, ApprovalSeamPolicy, enforce_action_approval};
use crate::plugins::PluginRegistry;
use crate::tools::{AuthorizationDecision, ToolAction, ToolAuthorizer};
use crate::{Message, Role};

/// 虚拟工具执行所需的 AgentLoop 依赖快照（借用型，零拷贝）。
#[derive(Clone, Copy)]
pub(super) struct VirtualDeps<'a> {
    pub registry: &'a PluginRegistry,
    pub authorizer: &'a dyn ToolAuthorizer,
    pub tool_allowlist: Option<&'a [String]>,
    pub event_bus: &'a crate::events::EventBus,
    pub approval_interceptor: Option<&'a dyn crate::approval::ApprovalInterceptor>,
    pub approval_gateway: Option<&'a dyn crate::approval::ApprovalGateway>,
    pub approval_cache: Option<&'a crate::approval::ApprovalCacheState>,
    pub question_gateway_available: bool,
}

/// plugin_manager 执行：list / enable / disable。改工具面必须过执行类审批；
/// list 虽只读，但同一动作面统一审批，避免策略双轨（plugin-manager D0）。
pub(super) fn execute_plugin_manager_tool(
    deps: VirtualDeps<'_>,
    call_id: &str,
    arguments: &Value,
) -> Message {
    // 名单与注册工具同口径（P1-3）：plugin_manager 能改能力面并清审批缓存，
    // 不足「目录查询无危害」类；profile 子代理名单不含它即拒，通用委托不受影响。
    if let Some(allowlist) = deps.tool_allowlist
        && !allowlist.iter().any(|allowed| allowed == "plugin_manager")
    {
        return tool_error_message(call_id, "Tool is outside the delegated tool scope.");
    }
    let payload = (|| -> Result<Value, String> {
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing required string field 'action'".to_owned())?;
        let target = if matches!(action, "enable" | "disable") {
            let id = arguments
                .get("plugin")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing required string field 'plugin'".to_owned())?;
            format!("{action}:{id}")
        } else {
            action.to_owned()
        };
        authorize_plugin_management(deps, &target)?;
        match action {
            "list" => serde_json::to_value(deps.registry.list_plugins())
                .map_err(|error| error.to_string()),
            "enable" | "disable" => {
                let id = arguments
                    .get("plugin")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing required string field 'plugin'".to_owned())?;
                deps.registry
                    .set_enabled(id, action == "enable")
                    .map_err(|error| error.to_string())?;
                // 授权缓存随遮蔽集变更失效（ADR-0016 决策 7；approval-cache
                // 场景 3）：启停任一方向都清空进程内批准，动作重新询问。
                if let Some(cache) = deps.approval_cache {
                    cache.invalidate_all();
                }
                Ok(json!({"id": id, "enabled": action == "enable"}))
            }
            other => Err(format!(
                "unknown action '{other}'; expected list, enable or disable"
            )),
        }
    })();
    let content = match payload {
        Ok(value) => value.to_string(),
        // 错误文案含模型可控的插件 ID，必须经 json! 转义，不能手拼 JSON 字符串。
        Err(error) => json!({"error": error}).to_string(),
    };
    Message {
        role: Role::Tool,
        content,
        attachments: Vec::new(),
        tool_calls: Vec::new(),
        tool_call_id: Some(call_id.to_owned()),
    }
}

pub(super) fn authorize_plugin_management(
    deps: VirtualDeps<'_>,
    target: &str,
) -> Result<(), String> {
    let action = ToolAction::ManagePlugins;
    let target_digest = crate::events::digest_prefix(target);
    let decision = deps.authorizer.authorize(&action);
    let decision_name = match decision {
        AuthorizationDecision::Allowed => "allowed",
        AuthorizationDecision::Denied => "denied",
        AuthorizationDecision::Indeterminate => "indeterminate",
    };
    crate::events::emit_authorization_decision(
        Some(deps.event_bus),
        "plugin_manager",
        Some(&target_digest),
        decision_name,
        "application_tier",
    );
    if decision != AuthorizationDecision::Allowed {
        return Err("denied".to_owned());
    }
    // 同 plugin_manager 虚拟工具动作面共用执行类审批缝；target 只以摘要入审计与缓存键。
    enforce_action_approval(
        Some(deps.event_bus),
        deps.approval_interceptor,
        deps.approval_gateway,
        &action,
        deps.authorizer.tier(),
        ApprovalAuditName::FixedTarget("manage_plugins", target_digest),
        ApprovalSeamPolicy {
            note_approval: false,
            pass_rationale: false,
            prompt_outcome_source: None,
            decline_denial_audit: true,
            deny_prefix: Some("approval denied"),
        },
    )
    .map_err(|error| error.to_string())
}

/// 虚拟工具执行：tool_catalog 返回目录 JSON；tool_search 子串匹配
/// 名称与描述，命中返回完整定义数组。纯只读查询，不走授权动作；
/// 定义面按名单过滤（P2-1）：与模型可见面一致，名单外定义不泄露。
pub(super) fn execute_virtual_tool(
    deps: VirtualDeps<'_>,
    call_id: &str,
    name: &str,
    arguments: &Value,
) -> Message {
    let mut definitions = deps.registry.tool_definitions();
    if let Some(allowlist) = deps.tool_allowlist {
        definitions.retain(|definition| allowlist.iter().any(|name| name == &definition.name));
    }
    if !deps.question_gateway_available {
        definitions.retain(|definition| {
            deps.registry
                .tool(&definition.name)
                .is_none_or(|tool| !tool.requires_interaction())
        });
    }
    let payload = if name == "tool_catalog" {
        serde_json::to_value(&definitions).unwrap_or_else(|_| Value::Array(vec![]))
    } else {
        let query = arguments
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_lowercase();
        let hits: Vec<crate::ToolDefinition> = definitions
            .into_iter()
            .filter(|definition| {
                definition.name.to_lowercase().contains(&query)
                    || definition.description.to_lowercase().contains(&query)
            })
            .collect();
        serde_json::to_value(&hits).unwrap_or_else(|_| Value::Array(vec![]))
    };
    Message {
        role: Role::Tool,
        content: payload.to_string(),
        tool_calls: Vec::new(),
        tool_call_id: Some(call_id.to_owned()),
        attachments: Vec::new(),
    }
}

/// 工具错误消息统一组装（agent.rs 的同名自由函数移入，原处 re-export）。
pub(super) fn tool_error_message(call_id: &str, error: &str) -> Message {
    Message {
        role: Role::Tool,
        content: json!({"error": error}).to_string(),
        tool_calls: Vec::new(),
        tool_call_id: Some(call_id.to_owned()),
        attachments: Vec::new(),
    }
}

/// 带类型化错误码的工具错误消息；无 code 时保持既有 `{"error":...}` 形状。
pub(super) fn tool_error_message_typed(call_id: &str, error: &crate::tools::ToolError) -> Message {
    let mut payload = json!({"error": error.to_string()});
    if let Some(code) = error.code() {
        payload["code"] = Value::String(code.to_owned());
    }
    Message {
        role: Role::Tool,
        content: payload.to_string(),
        tool_calls: Vec::new(),
        tool_call_id: Some(call_id.to_owned()),
        attachments: Vec::new(),
    }
}
