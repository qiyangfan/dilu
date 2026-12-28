//! provider 实现共享的小工具：凭据校验与 JSON 字段提取。
//!
//! 各 provider 的构造器与响应解析曾各自复制同一套判断，收敛到这里单一维护；
//! 错误种类与文案保持与原实现逐字一致。

use dilu_core::{Message, ProviderError, ProviderErrorKind, Role};
use serde_json::Value;

/// 校验 API key 非空（全空白视为缺失），通过则原样返回。
///
/// 注意返回的是未去空白的原值：构造器保存的 key 与传入值保持一致。
pub(crate) fn require_api_key(api_key: String) -> Result<String, ProviderError> {
    if api_key.trim().is_empty() {
        return Err(ProviderError::new(
            ProviderErrorKind::MissingCredential,
            None,
        ));
    }
    Ok(api_key)
}

/// 提取必填字符串字段；缺失或类型不符视为无效响应。
pub(crate) fn required_string(value: &Value, key: &str) -> Result<String, ProviderError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(invalid_response)
}

/// 提取必填 u64 字段；缺失或类型不符视为无效响应。
pub(crate) fn required_u64(value: &Value, key: &str) -> Result<u64, ProviderError> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(invalid_response)
}

/// 提取可选 u64 字段；缺失或类型不符返回 None（计量分解维度不猜）。
pub(crate) fn optional_u64(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_u64)
}

/// 双裸字段用量解析的共享主体（ADR-0004）：四个 parse_usage 只剩字段名
/// 与缓存维度映射的差异，不再各写一份 u64 提取。
pub(crate) fn parse_named_usage(
    value: &Value,
    input_key: &str,
    output_key: &str,
) -> Result<dilu_core::TokenUsage, ProviderError> {
    Ok(dilu_core::TokenUsage {
        input_tokens: required_u64(value, input_key)?,
        output_tokens: required_u64(value, output_key)?,
        cache_read_tokens: None,
        cache_creation_tokens: None,
    })
}

pub(crate) fn invalid_response() -> ProviderError {
    ProviderError::new(ProviderErrorKind::InvalidResponse, None)
}

/// 空 assistant 判定（P2 边界归一化契约）：无文本、无 tool_calls 的
/// assistant 消息不进请求体——无信息载荷，且各厂商对空 content/parts
/// 的拒收行为不一；openai_responses 既定口径为跳过，四协议统一。
pub(crate) fn is_empty_assistant(message: &Message) -> bool {
    message.role == Role::Assistant && message.content.is_empty() && message.tool_calls.is_empty()
}
