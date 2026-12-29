//! provider 实现共享的小工具：凭据校验与 JSON 字段提取。
//!
//! 各 provider 的构造器与响应解析曾各自复制同一套判断，收敛到这里单一维护；
//! 错误种类与文案保持与原实现逐字一致。

use dilu_core::{Message, ProviderError, ProviderErrorKind, Role, TokenUsage};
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

/// 提取可选 u64 字段：缺失/null 返回 None，存在但非无符号整数按协议错误处理。
pub(crate) fn optional_u64(value: &Value, key: &str) -> Result<Option<u64>, ProviderError> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(raw) => raw.as_u64().map(Some).ok_or_else(invalid_response),
    }
}

/// 读取嵌套对象中的可选 u64 字段；父字段缺失返回 None，类型不符报协议错误。
pub(crate) fn nested_optional_u64(
    value: &Value,
    object_key: &str,
    key: &str,
) -> Result<Option<u64>, ProviderError> {
    match value.get(object_key) {
        None | Some(Value::Null) => Ok(None),
        Some(object) if object.is_object() => optional_u64(object, key),
        Some(_) => Err(invalid_response()),
    }
}

/// 读取 provider 回报的美元费用并转成微美元；缺失或非数字返回 None。
/// 用十进制字符串换算，避免把费用先转成 f64 再累加造成误差。
pub(crate) fn optional_reported_cost_microusd(value: &Value, key: &str) -> Option<u64> {
    match value.get(key)? {
        Value::Number(number) => parse_decimal_microusd(&number.to_string()),
        _ => None,
    }
}

fn parse_decimal_microusd(raw: &str) -> Option<u64> {
    if raw.starts_with('-') {
        return None;
    }
    let (mantissa, exponent) = match raw.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().ok()?),
        None => (raw, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    if !whole
        .bytes()
        .chain(fraction.bytes())
        .all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let digits = format!("{whole}{fraction}").parse::<u128>().ok()?;
    let power = exponent - i32::try_from(fraction.len()).ok()? + 6;
    let micros = if power >= 0 {
        digits.checked_mul(10_u128.checked_pow(u32::try_from(power).ok()?)?)?
    } else {
        let divisor = 10_u128.checked_pow(u32::try_from(-power).ok()?)?;
        digits.checked_add(divisor / 2)?.checked_div(divisor)?
    };
    u64::try_from(micros).ok()
}

/// 统一校验归一化用量：非法子集/溢出转协议错误，不饱和截断。
pub(crate) fn validate_usage(usage: TokenUsage) -> Result<TokenUsage, ProviderError> {
    usage.validate().map_err(|_| invalid_response())?;
    Ok(usage)
}

/// 双裸字段用量解析的共享主体（ADR-0004）：四个 parse_usage 只剩字段名
/// 与缓存维度映射的差异，不再各写一份 u64 提取。
pub(crate) fn parse_named_usage(
    value: &Value,
    input_key: &str,
    output_key: &str,
) -> Result<TokenUsage, ProviderError> {
    Ok(TokenUsage {
        input_tokens: required_u64(value, input_key)?,
        output_tokens: required_u64(value, output_key)?,
        ..TokenUsage::default()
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
