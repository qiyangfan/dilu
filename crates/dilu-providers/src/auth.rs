//! 统一认证：认证模式到请求头的唯一映射，以及带认证/自定义头的 JSON POST。
//!
//! 凭据值只在本模块落进请求头，不拼进 URL、不写日志、不进入错误文本；
//! 任何认证头/自定义头都经 ProviderHttpClient 原有出入口发送（TLS 校验、
//! 禁止重定向、超时与 16MiB 上限保持不变）。

use std::collections::BTreeMap;

use dilu_core::{AuthMode, ProviderError, ProviderErrorKind};
use serde_json::Value;

use crate::http::ProviderHttpClient;
use crate::sigv4::{SigV4Credentials, SigV4Request, current_timestamp, sign_request};

#[derive(Clone, Debug)]
pub(crate) enum ProviderAuth {
    None,
    Header {
        name: &'static str,
        value: String,
    },
    BedrockSigv4 {
        region: String,
        credentials: SigV4Credentials,
    },
}

impl ProviderAuth {
    /// 从环境变量表加载凭据；缺失或全空白按 MissingCredential 失败，不访问网络。
    pub(crate) fn load(
        mode: AuthMode,
        credential_env: Option<&str>,
        lookup: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self, ProviderError> {
        match mode {
            AuthMode::None => Ok(Self::None),
            AuthMode::BedrockSigv4 => {
                let access_key = load_secret(lookup, "AWS_ACCESS_KEY_ID")?;
                let secret_key = load_secret(lookup, "AWS_SECRET_ACCESS_KEY")?;
                let session_token = lookup("AWS_SESSION_TOKEN")
                    .map(|value| value.trim().to_owned())
                    .filter(|value| !value.is_empty());
                let region = lookup("AWS_REGION")
                    .or_else(|| lookup("AWS_DEFAULT_REGION"))
                    .map(|value| value.trim().to_owned())
                    .filter(|value| !value.is_empty())
                    .ok_or_else(missing_credential)?;
                Ok(Self::BedrockSigv4 {
                    region,
                    credentials: SigV4Credentials {
                        access_key,
                        secret_key,
                        session_token,
                    },
                })
            }
            header => {
                let env = credential_env.ok_or_else(missing_credential)?;
                let value = load_secret(lookup, env)?;
                let name = match header {
                    AuthMode::Bearer | AuthMode::BedrockBearer => "authorization",
                    AuthMode::XApiKey => "x-api-key",
                    AuthMode::ApiKey => "api-key",
                    AuthMode::XGoogApiKey => "x-goog-api-key",
                    AuthMode::None | AuthMode::BedrockSigv4 => return Ok(Self::None),
                };
                let value = if matches!(header, AuthMode::Bearer | AuthMode::BedrockBearer) {
                    format!("Bearer {value}")
                } else {
                    value
                };
                Ok(Self::Header { name, value })
            }
        }
    }

    /// 显式构造（既有适配器测试/本地构造器使用），值与 `new(api_key)` 保持同形。
    pub(crate) fn bearer(api_key: String) -> Self {
        Self::Header {
            name: "authorization",
            value: format!("Bearer {api_key}"),
        }
    }

    pub(crate) fn x_api_key(api_key: String) -> Self {
        Self::Header {
            name: "x-api-key",
            value: api_key,
        }
    }

    pub(crate) fn x_goog_api_key(api_key: String) -> Self {
        Self::Header {
            name: "x-goog-api-key",
            value: api_key,
        }
    }
}

fn load_secret(
    lookup: &dyn Fn(&str) -> Option<String>,
    name: &str,
) -> Result<String, ProviderError> {
    let value = lookup(name)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .ok_or_else(missing_credential)?;
    Ok(value)
}

fn missing_credential() -> ProviderError {
    ProviderError::new(ProviderErrorKind::MissingCredential, None)
}

/// 发送带认证与自定义头的 JSON POST；认证头覆盖同名的自定义头，禁止自定义头
/// 再覆写认证结果（解析阶段已拦截，这里再按认证优先兜底）。
pub(crate) fn post_json_authenticated(
    client: &ProviderHttpClient,
    url: &str,
    auth: &ProviderAuth,
    custom_headers: &BTreeMap<String, String>,
    body: &Value,
) -> Result<Value, ProviderError> {
    let encoded = serde_json::to_vec(body)
        .map_err(|_| ProviderError::new(ProviderErrorKind::InvalidResponse, None))?;
    let mut headers: Vec<(String, String)> = custom_headers
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    match auth {
        ProviderAuth::None => {}
        ProviderAuth::Header { name, value } => {
            headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
            headers.push(((*name).to_owned(), value.clone()));
        }
        ProviderAuth::BedrockSigv4 {
            region,
            credentials,
        } => {
            let timestamp = current_timestamp()
                .ok_or_else(|| ProviderError::new(ProviderErrorKind::InvalidEndpoint, None))?;
            headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case("content-type"));
            headers.push(("content-type".to_owned(), "application/json".to_owned()));
            let signed = sign_request(&SigV4Request {
                method: "POST",
                url,
                existing_headers: &headers,
                payload: &encoded,
                region,
                service: "bedrock",
                credentials,
                timestamp: &timestamp,
            })?;
            headers = signed.headers;
        }
    }
    let header_refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    client.post_json(url, &header_refs, body)
}
