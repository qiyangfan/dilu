//! provider 实现共享的小工具：凭据校验与 JSON 字段提取。
//!
//! 各 provider 的构造器与响应解析曾各自复制同一套判断，收敛到这里单一维护；
//! 错误种类与文案保持与原实现逐字一致。

use dilu_core::{ProviderError, ProviderErrorKind};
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

pub(crate) fn invalid_response() -> ProviderError {
    ProviderError::new(ProviderErrorKind::InvalidResponse, None)
}
