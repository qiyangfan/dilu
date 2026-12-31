//! 供应商预设与配置解析：把配置字段解析成协议、端点、认证与选项。
//!
//! 本模块只做确定性的字段解析与校验，不读取环境变量、不发送请求，也不在错误
//! 中回显配置值或密钥。

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use dilu_core::{AuthMode, ProtocolId, Provider, ProviderError, ProviderErrorKind, VendorId};

use crate::auth::ProviderAuth;
use crate::openai_compat::OpenAiCompatConfig;
use crate::{
    AnthropicProvider, BedrockConverseProvider, GeminiProvider, OpenAiChatProvider,
    OpenAiResponsesProvider,
};

#[derive(Clone, Debug, Default)]
pub struct ProviderConfigInput {
    pub vendor: Option<String>,
    pub protocol: Option<String>,
    pub base_url: Option<String>,
    pub auth: Option<String>,
    pub credential_env: Option<String>,
    pub options: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresetSource {
    pub documentation_url: &'static str,
    pub verified_at: &'static str,
}

#[derive(Clone, Debug)]
pub struct ResolvedProviderConfig {
    pub vendor: VendorId,
    pub protocol: ProtocolId,
    pub endpoint: String,
    pub auth: AuthMode,
    pub credential_env: Option<String>,
    pub options: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
    pub default_model: Option<&'static str>,
    pub source: Option<PresetSource>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolveError {
    pub field: String,
    pub message: String,
}

impl ResolveError {
    fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for ResolveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "provider config field `{}`: {}",
            self.field, self.message
        )
    }
}

impl std::error::Error for ResolveError {}

const VERIFIED_AT: &str = "2026-12-31";

const ANTHROPIC_DOCS: &str = "https://docs.anthropic.com/en/api/messages";
const OPENAI_DOCS: &str = "https://platform.openai.com/docs/api-reference/chat";
const GOOGLE_DOCS: &str = "https://ai.google.dev/api/generate-content";
const DEEPSEEK_DOCS: &str = "https://api-docs.deepseek.com/api/create-chat-completion";
const QWEN_DOCS: &str = "https://help.aliyun.com/zh/model-studio/developer-reference/compatibility-of-openai-with-dashscope";
const ZHIPU_DOCS: &str = "https://docs.bigmodel.cn/cn/guide/start/model-overview";
const MOONSHOT_DOCS: &str = "https://platform.moonshot.cn/docs/api/chat";
const MINIMAX_DOCS: &str = "https://platform.minimaxi.com/document/ChatCompletion%20v2";
const VOLCENGINE_DOCS: &str = "https://www.volcengine.com/docs/82379/1298454";
const STEPFUN_DOCS: &str = "https://platform.stepfun.com/docs/llm/text";
const XAI_DOCS: &str = "https://docs.x.ai/docs/api-reference";
const MISTRAL_DOCS: &str = "https://docs.mistral.ai/api/";
const GROQ_DOCS: &str = "https://console.groq.com/docs/api-reference";
const OPENROUTER_DOCS: &str = "https://openrouter.ai/docs/api-reference/overview";
const TOGETHER_DOCS: &str = "https://docs.together.ai/reference/chat-completions";
const FIREWORKS_DOCS: &str = "https://docs.fireworks.ai/api-reference/post-chatcompletions";
const SILICONFLOW_DOCS: &str =
    "https://docs.siliconflow.cn/en/api-reference/chat-completions/chat-completions";
const AZURE_DOCS: &str = "https://learn.microsoft.com/en-us/azure/ai-foundry/openai/reference";
const VERTEX_DOCS: &str =
    "https://cloud.google.com/vertex-ai/generative-ai/docs/model-reference/inference";
const BEDROCK_DOCS: &str =
    "https://docs.aws.amazon.com/bedrock/latest/APIReference/API_runtime_Converse.html";
const OLLAMA_DOCS: &str = "https://docs.ollama.com/api/openai-compatibility";
const LMSTUDIO_DOCS: &str = "https://lmstudio.ai/docs/developer/openai-compat";

struct Preset {
    slug: &'static str,
    aliases: &'static [&'static str],
    protocols: &'static [ProtocolId],
    default_protocol: ProtocolId,
    default_auth: AuthMode,
    credential_env: Option<&'static str>,
    options: &'static [&'static str],
    documentation_url: &'static str,
}

const PRESETS: &[Preset] = &[
    Preset {
        slug: "anthropic",
        aliases: &[],
        protocols: &[ProtocolId::Anthropic],
        default_protocol: ProtocolId::Anthropic,
        default_auth: AuthMode::XApiKey,
        credential_env: Some("ANTHROPIC_API_KEY"),
        options: &[],
        documentation_url: ANTHROPIC_DOCS,
    },
    Preset {
        slug: "openai",
        aliases: &[],
        protocols: &[ProtocolId::OpenAiChat, ProtocolId::OpenAiResponses],
        default_protocol: ProtocolId::OpenAiChat,
        default_auth: AuthMode::Bearer,
        credential_env: Some("OPENAI_API_KEY"),
        options: &[],
        documentation_url: OPENAI_DOCS,
    },
    Preset {
        slug: "google",
        aliases: &["gemini"],
        protocols: &[ProtocolId::Gemini],
        default_protocol: ProtocolId::Gemini,
        default_auth: AuthMode::XGoogApiKey,
        credential_env: Some("GEMINI_API_KEY"),
        options: &[],
        documentation_url: GOOGLE_DOCS,
    },
    Preset {
        slug: "deepseek",
        aliases: &[],
        protocols: &[ProtocolId::OpenAiChat, ProtocolId::Anthropic],
        default_protocol: ProtocolId::OpenAiChat,
        default_auth: AuthMode::Bearer,
        credential_env: Some("DEEPSEEK_API_KEY"),
        options: &[],
        documentation_url: DEEPSEEK_DOCS,
    },
    Preset {
        slug: "qwen",
        aliases: &["dashscope"],
        protocols: &[ProtocolId::OpenAiChat, ProtocolId::Anthropic],
        default_protocol: ProtocolId::OpenAiChat,
        default_auth: AuthMode::Bearer,
        credential_env: Some("DASHSCOPE_API_KEY"),
        options: &[],
        documentation_url: QWEN_DOCS,
    },
    Preset {
        slug: "zhipu",
        aliases: &["zai", "glm"],
        protocols: &[ProtocolId::OpenAiChat, ProtocolId::Anthropic],
        default_protocol: ProtocolId::OpenAiChat,
        default_auth: AuthMode::Bearer,
        credential_env: Some("ZHIPU_API_KEY"),
        options: &[],
        documentation_url: ZHIPU_DOCS,
    },
    Preset {
        slug: "moonshot",
        aliases: &["kimi"],
        protocols: &[ProtocolId::OpenAiChat],
        default_protocol: ProtocolId::OpenAiChat,
        default_auth: AuthMode::Bearer,
        credential_env: Some("MOONSHOT_API_KEY"),
        options: &[],
        documentation_url: MOONSHOT_DOCS,
    },
    Preset {
        slug: "minimax",
        aliases: &[],
        protocols: &[ProtocolId::OpenAiChat],
        default_protocol: ProtocolId::OpenAiChat,
        default_auth: AuthMode::Bearer,
        credential_env: Some("MINIMAX_API_KEY"),
        options: &[],
        documentation_url: MINIMAX_DOCS,
    },
    Preset {
        slug: "volcengine",
        aliases: &["ark"],
        protocols: &[ProtocolId::OpenAiChat, ProtocolId::Anthropic],
        default_protocol: ProtocolId::OpenAiChat,
        default_auth: AuthMode::Bearer,
        credential_env: Some("ARK_API_KEY"),
        options: &[],
        documentation_url: VOLCENGINE_DOCS,
    },
    Preset {
        slug: "stepfun",
        aliases: &[],
        protocols: &[ProtocolId::OpenAiChat],
        default_protocol: ProtocolId::OpenAiChat,
        default_auth: AuthMode::Bearer,
        credential_env: Some("STEPFUN_API_KEY"),
        options: &[],
        documentation_url: STEPFUN_DOCS,
    },
    Preset {
        slug: "xai",
        aliases: &[],
        protocols: &[ProtocolId::OpenAiChat],
        default_protocol: ProtocolId::OpenAiChat,
        default_auth: AuthMode::Bearer,
        credential_env: Some("XAI_API_KEY"),
        options: &[],
        documentation_url: XAI_DOCS,
    },
    Preset {
        slug: "mistral",
        aliases: &[],
        protocols: &[ProtocolId::OpenAiChat],
        default_protocol: ProtocolId::OpenAiChat,
        default_auth: AuthMode::Bearer,
        credential_env: Some("MISTRAL_API_KEY"),
        options: &[],
        documentation_url: MISTRAL_DOCS,
    },
    Preset {
        slug: "groq",
        aliases: &[],
        protocols: &[ProtocolId::OpenAiChat],
        default_protocol: ProtocolId::OpenAiChat,
        default_auth: AuthMode::Bearer,
        credential_env: Some("GROQ_API_KEY"),
        options: &[],
        documentation_url: GROQ_DOCS,
    },
    Preset {
        slug: "openrouter",
        aliases: &[],
        protocols: &[ProtocolId::OpenAiChat],
        default_protocol: ProtocolId::OpenAiChat,
        default_auth: AuthMode::Bearer,
        credential_env: Some("OPENROUTER_API_KEY"),
        options: &[],
        documentation_url: OPENROUTER_DOCS,
    },
    Preset {
        slug: "together",
        aliases: &[],
        protocols: &[ProtocolId::OpenAiChat],
        default_protocol: ProtocolId::OpenAiChat,
        default_auth: AuthMode::Bearer,
        credential_env: Some("TOGETHER_API_KEY"),
        options: &[],
        documentation_url: TOGETHER_DOCS,
    },
    Preset {
        slug: "fireworks",
        aliases: &[],
        protocols: &[ProtocolId::OpenAiChat],
        default_protocol: ProtocolId::OpenAiChat,
        default_auth: AuthMode::Bearer,
        credential_env: Some("FIREWORKS_API_KEY"),
        options: &[],
        documentation_url: FIREWORKS_DOCS,
    },
    Preset {
        slug: "siliconflow",
        aliases: &[],
        protocols: &[ProtocolId::OpenAiChat],
        default_protocol: ProtocolId::OpenAiChat,
        default_auth: AuthMode::Bearer,
        credential_env: Some("SILICONFLOW_API_KEY"),
        options: &[],
        documentation_url: SILICONFLOW_DOCS,
    },
    Preset {
        slug: "azure_openai",
        aliases: &[],
        protocols: &[ProtocolId::OpenAiChat, ProtocolId::OpenAiResponses],
        default_protocol: ProtocolId::OpenAiChat,
        default_auth: AuthMode::ApiKey,
        credential_env: Some("AZURE_OPENAI_API_KEY"),
        options: &["resource", "deployment", "api_version"],
        documentation_url: AZURE_DOCS,
    },
    Preset {
        slug: "vertex",
        aliases: &["google-vertex", "google_vertex"],
        protocols: &[ProtocolId::Gemini],
        default_protocol: ProtocolId::Gemini,
        default_auth: AuthMode::Bearer,
        credential_env: Some("GOOGLE_ACCESS_TOKEN"),
        options: &["project", "location"],
        documentation_url: VERTEX_DOCS,
    },
    Preset {
        slug: "aws_bedrock",
        aliases: &["bedrock"],
        protocols: &[ProtocolId::BedrockConverse],
        default_protocol: ProtocolId::BedrockConverse,
        default_auth: AuthMode::BedrockSigv4,
        credential_env: Some("AWS_BEARER_TOKEN_BEDROCK"),
        options: &["region"],
        documentation_url: BEDROCK_DOCS,
    },
    Preset {
        slug: "ollama",
        aliases: &[],
        protocols: &[ProtocolId::OpenAiChat],
        default_protocol: ProtocolId::OpenAiChat,
        default_auth: AuthMode::None,
        credential_env: None,
        options: &[],
        documentation_url: OLLAMA_DOCS,
    },
    Preset {
        slug: "lmstudio",
        aliases: &[],
        protocols: &[ProtocolId::OpenAiChat],
        default_protocol: ProtocolId::OpenAiChat,
        default_auth: AuthMode::None,
        credential_env: None,
        options: &[],
        documentation_url: LMSTUDIO_DOCS,
    },
];

fn preset(slug: &str) -> Option<&'static Preset> {
    let key = slug.trim().to_ascii_lowercase();
    PRESETS
        .iter()
        .find(|preset| preset.slug == key || preset.aliases.contains(&key.as_str()))
}

/// 解析配置字段；调用方需先做字段归一化（去空白等）。
pub fn resolve_provider_config(
    input: &ProviderConfigInput,
) -> Result<ResolvedProviderConfig, ResolveError> {
    let raw_vendor = input
        .vendor
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let raw_protocol = input
        .protocol
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if raw_vendor.is_none() && raw_protocol.is_none() {
        return Err(ResolveError::new(
            "vendor",
            "vendor or protocol is required",
        ));
    }

    // 旧 `openai-compatible` 端点使用无认证的 OpenAI Chat 协议，并允许自定义 base_url。
    let legacy_vendor_compat = raw_vendor.is_some_and(|raw| {
        matches!(
            raw.to_ascii_lowercase().as_str(),
            "openai-compatible" | "openai_compatible"
        )
    });
    let legacy_protocol_compat = raw_protocol.is_some_and(|raw| {
        matches!(
            raw.to_ascii_lowercase().as_str(),
            "openai-compatible" | "openai_compatible"
        )
    });
    let legacy_compat = if raw_vendor.is_some() {
        legacy_vendor_compat && (raw_protocol.is_none() || legacy_protocol_compat)
    } else {
        legacy_protocol_compat
    };

    let vendor = match raw_vendor {
        Some(raw) => VendorId::parse(raw)
            .map_err(|_| ResolveError::new("vendor", "vendor slug is invalid"))?,
        None => {
            if legacy_protocol_compat {
                VendorId::from_static("custom")
            } else {
                let protocol = parse_protocol(raw_protocol.unwrap_or_default())?;
                match protocol {
                    ProtocolId::Anthropic => VendorId::from_static("anthropic"),
                    ProtocolId::OpenAiChat | ProtocolId::OpenAiResponses => {
                        VendorId::from_static("openai")
                    }
                    ProtocolId::Gemini => VendorId::from_static("google"),
                    ProtocolId::BedrockConverse => VendorId::from_static("aws_bedrock"),
                }
            }
        }
    };

    let builtin = preset(raw_vendor.unwrap_or(vendor.as_str()));
    let protocol = match raw_protocol {
        Some(raw) => parse_protocol(raw)?,
        None if legacy_vendor_compat => ProtocolId::OpenAiChat,
        None => builtin
            .map(|preset| preset.default_protocol)
            .ok_or_else(|| {
                ResolveError::new("protocol", "protocol is required for an unknown vendor")
            })?,
    };
    if legacy_compat && input.base_url.is_none() {
        return Err(ResolveError::new(
            "base_url",
            "base_url is required for an unknown vendor",
        ));
    }

    if let Some(preset) = builtin {
        if raw_protocol.is_some()
            && !preset.protocols.contains(&protocol)
            && input.base_url.is_none()
        {
            return Err(ResolveError::new(
                "protocol",
                format!(
                    "protocol `{}` is not supported by vendor `{}` without base_url",
                    protocol, vendor
                ),
            ));
        }
    } else {
        if raw_protocol.is_none() && !legacy_vendor_compat {
            return Err(ResolveError::new(
                "protocol",
                "protocol is required for an unknown vendor",
            ));
        }
        if input.base_url.is_none() {
            return Err(ResolveError::new(
                "base_url",
                "base_url is required for an unknown vendor",
            ));
        }
    }

    let auth = match input
        .auth
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(raw) => {
            AuthMode::parse(raw).map_err(|_| ResolveError::new("auth", "auth mode is invalid"))?
        }
        None if legacy_compat => AuthMode::None,
        None => builtin.map_or_else(|| protocol.default_auth(), |preset| preset.default_auth),
    };
    // Azure 支持 api-key 与 Entra bearer；其他预设遵循协议默认/显式值。
    if vendor.as_str() == "vertex" && auth != AuthMode::Bearer {
        return Err(ResolveError::new(
            "auth",
            format!("auth `{auth}` is not supported by vendor `vertex`; use bearer"),
        ));
    }
    if !auth.supports_protocol(protocol) {
        return Err(ResolveError::new(
            "auth",
            format!(
                "auth `{}` is not supported by protocol `{}`",
                auth, protocol
            ),
        ));
    }

    // 本地无认证预设可以显式切换到需要凭据的模式。
    let credential_env = input
        .credential_env
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);

    let mut credential_env = credential_env.or_else(|| {
        if auth == AuthMode::BedrockSigv4 || auth == AuthMode::None {
            None
        } else {
            builtin
                .and_then(|preset| preset.credential_env)
                .map(str::to_owned)
        }
    });

    if auth == AuthMode::BedrockSigv4 && input.credential_env.is_some() {
        return Err(ResolveError::new(
            "credential_env",
            "bedrock_sigv4 does not use credential_env",
        ));
    }
    if matches!(auth, AuthMode::BedrockBearer) && credential_env.is_none() {
        credential_env = Some("AWS_BEARER_TOKEN_BEDROCK".to_owned());
    }
    if !matches!(auth, AuthMode::None | AuthMode::BedrockSigv4) && credential_env.is_none() {
        return Err(ResolveError::new(
            "credential_env",
            "credential_env is required for this auth mode",
        ));
    }

    if let Some(preset) = builtin {
        for key in input.options.keys() {
            if !preset.options.contains(&key.as_str()) {
                return Err(ResolveError::new(
                    format!("options.{key}"),
                    "option is not supported by this provider",
                ));
            }
        }
    } else if let Some(key) = input.options.keys().next() {
        return Err(ResolveError::new(
            format!("options.{key}"),
            "option is not supported by this provider",
        ));
    }

    let base_url = match input
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(raw) => {
            validate_base_url(raw)?;
            Some(raw.trim_end_matches('/').to_owned())
        }
        None => None,
    };

    let options = validate_options(vendor.as_str(), &input.options, base_url.as_ref())?;
    let endpoint = resolve_endpoint(
        vendor.as_str(),
        protocol,
        base_url.as_deref(),
        &options,
        builtin.is_some(),
    )?;
    let headers = validate_headers(&input.headers)?;

    let default_model = default_model(vendor.as_str());
    Ok(ResolvedProviderConfig {
        vendor,
        protocol,
        endpoint,
        auth,
        credential_env,
        options,
        headers,
        default_model,
        source: builtin.map(|preset| PresetSource {
            documentation_url: preset.documentation_url,
            verified_at: VERIFIED_AT,
        }),
    })
}

fn parse_protocol(raw: &str) -> Result<ProtocolId, ResolveError> {
    ProtocolId::parse(raw).map_err(|_| ResolveError::new("protocol", "protocol is invalid"))
}

fn default_model(vendor: &str) -> Option<&'static str> {
    match vendor {
        "google" => Some("gemini-3.5-flash-lite"),
        "deepseek" => Some("deepseek-flash"),
        _ => None,
    }
}

fn validate_options(
    vendor: &str,
    options: &BTreeMap<String, String>,
    base_url: Option<&String>,
) -> Result<BTreeMap<String, String>, ResolveError> {
    let mut validated = BTreeMap::new();
    for (key, value) in options {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(ResolveError::new(
                format!("options.{key}"),
                "option is required and cannot be empty",
            ));
        }
        let valid = match (vendor, key.as_str()) {
            ("azure_openai", "resource") => {
                valid_segment(trimmed, 1, 64, |c| c.is_ascii_alphanumeric() || c == '-')
            }
            ("azure_openai", "deployment") => valid_segment(trimmed, 1, 64, |c| {
                c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')
            }),
            ("azure_openai", "api_version") => AZURE_API_VERSIONS.contains(&trimmed),
            ("vertex", "project") => valid_segment(trimmed, 6, 30, |c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'
            }),
            ("vertex", "location") => valid_segment(trimmed, 1, 32, |c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'
            }),
            ("aws_bedrock", "region") => valid_segment(trimmed, 3, 32, |c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'
            }),
            _ => false,
        };
        if !valid {
            return Err(ResolveError::new(
                format!("options.{key}"),
                "option value is not allowed",
            ));
        }
        validated.insert(key.clone(), trimmed.to_owned());
    }

    match vendor {
        "azure_openai" => {
            if base_url.is_none() && !validated.contains_key("resource") {
                return Err(ResolveError::new(
                    "options.resource",
                    "resource is required without base_url",
                ));
            }
            for key in ["deployment", "api_version"] {
                if !validated.contains_key(key) {
                    return Err(ResolveError::new(
                        format!("options.{key}"),
                        format!("{key} is required"),
                    ));
                }
            }
        }
        "vertex" => {
            for key in ["project", "location"] {
                if !validated.contains_key(key) {
                    return Err(ResolveError::new(
                        format!("options.{key}"),
                        format!("{key} is required"),
                    ));
                }
            }
        }
        "aws_bedrock" if !validated.contains_key("region") => {
            return Err(ResolveError::new("options.region", "region is required"));
        }
        _ => {}
    }
    Ok(validated)
}

const AZURE_API_VERSIONS: &[&str] = &[
    "2023-05-15",
    "2024-02-01",
    "2024-06-01",
    "2024-08-01-preview",
    "2024-10-21",
    "2024-12-01-preview",
    "2025-01-01-preview",
    "2025-03-01-preview",
    "2025-04-01-preview",
];

fn valid_segment(value: &str, min: usize, max: usize, allowed: impl Fn(char) -> bool) -> bool {
    let len = value.chars().count();
    len >= min && len <= max && value.chars().all(allowed)
}

fn validate_base_url(raw: &str) -> Result<(), ResolveError> {
    validate_url(raw, false).map_err(|message| ResolveError::new("base_url", message))
}

pub(crate) fn validate_url(raw: &str, allow_query: bool) -> Result<(), &'static str> {
    if raw.is_empty() || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("endpoint is invalid");
    }
    let Some((scheme, remainder)) = raw.split_once("://") else {
        return Err("endpoint must be an absolute URL");
    };
    let is_https = scheme.eq_ignore_ascii_case("https");
    let is_http = scheme.eq_ignore_ascii_case("http");
    if !is_https && !is_http {
        return Err("endpoint scheme must be https or loopback http");
    }
    if remainder.is_empty() {
        return Err("endpoint host is required");
    }
    if remainder.contains('#') {
        return Err("endpoint must not contain a fragment");
    }
    if !allow_query && remainder.contains('?') {
        return Err("endpoint must not contain a query string");
    }
    let (authority, tail) = remainder.split_once(['/', '?']).unwrap_or((remainder, ""));
    if authority.is_empty() || authority.contains('@') {
        return Err("endpoint must not contain userinfo");
    }
    if authority.contains('\\') || tail.contains('\\') {
        return Err("endpoint contains invalid characters");
    }
    let (host, port) = parse_authority(authority)?;
    if host.is_empty() {
        return Err("endpoint host is required");
    }
    if let Some(port) = port
        && (port.is_empty() || port.parse::<u16>().is_err())
    {
        return Err("endpoint port is invalid");
    }
    if host.len() > 253
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | ':'))
    {
        return Err("endpoint host is invalid");
    }
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback());
    if !is_https && !loopback {
        return Err("endpoint must use https unless it targets loopback");
    }
    Ok(())
}

fn parse_authority(authority: &str) -> Result<(&str, Option<&str>), &'static str> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, suffix) = rest.split_once(']').ok_or("endpoint host is invalid")?;
        let port = if suffix.is_empty() {
            None
        } else {
            Some(suffix.strip_prefix(':').ok_or("endpoint port is invalid")?)
        };
        Ok((host, port))
    } else {
        let mut parts = authority.split(':');
        let host = parts.next().ok_or("endpoint host is required")?;
        let port = parts.next();
        if parts.next().is_some() {
            return Err("endpoint port is invalid");
        }
        Ok((host, port))
    }
}

fn resolve_endpoint(
    vendor: &str,
    protocol: ProtocolId,
    base_url: Option<&str>,
    options: &BTreeMap<String, String>,
    builtin: bool,
) -> Result<String, ResolveError> {
    if let Some(base_url) = base_url {
        let endpoint = match (vendor, protocol) {
            ("azure_openai", ProtocolId::OpenAiChat) => {
                azure_endpoint(base_url, options, "chat/completions")?
            }
            ("azure_openai", ProtocolId::OpenAiResponses) => {
                azure_endpoint(base_url, options, "responses")?
            }
            ("vertex", ProtocolId::Gemini) => vertex_endpoint(base_url, options)?,
            (_, ProtocolId::Anthropic) => {
                if base_url.ends_with("/v1") {
                    format!("{base_url}/messages")
                } else if base_url.ends_with("/v1/messages") || base_url.ends_with("/messages") {
                    base_url.to_owned()
                } else {
                    format!("{base_url}/v1/messages")
                }
            }
            (_, ProtocolId::OpenAiChat) => {
                if base_url.ends_with("/chat/completions") {
                    base_url.to_owned()
                } else {
                    format!("{base_url}/chat/completions")
                }
            }
            (_, ProtocolId::OpenAiResponses) => {
                if base_url.ends_with("/responses") {
                    base_url.to_owned()
                } else {
                    format!("{base_url}/responses")
                }
            }
            (_, ProtocolId::Gemini) => base_url.to_owned(),
            (_, ProtocolId::BedrockConverse) => {
                if base_url.contains("{model}") {
                    base_url.to_owned()
                } else {
                    format!("{base_url}/model/{{model}}/converse")
                }
            }
        };
        return Ok(endpoint);
    }

    if !builtin {
        return Err(ResolveError::new("base_url", "base_url is required"));
    }

    let endpoint = match (vendor, protocol) {
        ("anthropic", ProtocolId::Anthropic) => "https://api.anthropic.com/v1/messages".to_owned(),
        ("openai", ProtocolId::OpenAiChat) => {
            "https://api.openai.com/v1/chat/completions".to_owned()
        }
        ("openai", ProtocolId::OpenAiResponses) => "https://api.openai.com/v1/responses".to_owned(),
        ("google", ProtocolId::Gemini) => {
            "https://generativelanguage.googleapis.com/v1beta".to_owned()
        }
        ("deepseek", ProtocolId::OpenAiChat) => {
            "https://api.deepseek.com/v1/chat/completions".to_owned()
        }
        ("deepseek", ProtocolId::Anthropic) => {
            "https://api.deepseek.com/anthropic/v1/messages".to_owned()
        }
        ("qwen", ProtocolId::OpenAiChat) => {
            "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions".to_owned()
        }
        ("qwen", ProtocolId::Anthropic) => {
            "https://dashscope.aliyuncs.com/apps/anthropic/v1/messages".to_owned()
        }
        ("zhipu", ProtocolId::OpenAiChat) => {
            "https://open.bigmodel.cn/api/paas/v4/chat/completions".to_owned()
        }
        ("zhipu", ProtocolId::Anthropic) => {
            "https://open.bigmodel.cn/api/anthropic/v1/messages".to_owned()
        }
        ("moonshot", ProtocolId::OpenAiChat) => {
            "https://api.moonshot.cn/v1/chat/completions".to_owned()
        }
        ("minimax", ProtocolId::OpenAiChat) => {
            "https://api.minimaxi.com/v1/chat/completions".to_owned()
        }
        ("volcengine", ProtocolId::OpenAiChat) => {
            "https://ark.cn-beijing.volces.com/api/v3/chat/completions".to_owned()
        }
        ("volcengine", ProtocolId::Anthropic) => {
            "https://ark.cn-beijing.volces.com/api/v3/anthropic/v1/messages".to_owned()
        }
        ("stepfun", ProtocolId::OpenAiChat) => {
            "https://api.stepfun.com/v1/chat/completions".to_owned()
        }
        ("xai", ProtocolId::OpenAiChat) => "https://api.x.ai/v1/chat/completions".to_owned(),
        ("mistral", ProtocolId::OpenAiChat) => {
            "https://api.mistral.ai/v1/chat/completions".to_owned()
        }
        ("groq", ProtocolId::OpenAiChat) => {
            "https://api.groq.com/openai/v1/chat/completions".to_owned()
        }
        ("openrouter", ProtocolId::OpenAiChat) => {
            "https://openrouter.ai/api/v1/chat/completions".to_owned()
        }
        ("together", ProtocolId::OpenAiChat) => {
            "https://api.together.xyz/v1/chat/completions".to_owned()
        }
        ("fireworks", ProtocolId::OpenAiChat) => {
            "https://api.fireworks.ai/inference/v1/chat/completions".to_owned()
        }
        ("siliconflow", ProtocolId::OpenAiChat) => {
            "https://api.siliconflow.cn/v1/chat/completions".to_owned()
        }
        ("azure_openai", ProtocolId::OpenAiChat) => {
            let resource = required_option(options, "resource")?;
            azure_endpoint(
                &format!("https://{resource}.openai.azure.com"),
                options,
                "chat/completions",
            )?
        }
        ("azure_openai", ProtocolId::OpenAiResponses) => {
            let resource = required_option(options, "resource")?;
            azure_endpoint(
                &format!("https://{resource}.openai.azure.com"),
                options,
                "responses",
            )?
        }
        ("vertex", ProtocolId::Gemini) => {
            let project = required_option(options, "project")?;
            let location = required_option(options, "location")?;
            format!(
                "https://{location}-aiplatform.googleapis.com/v1/projects/{project}/locations/{location}/publishers/google/models/{{model}}:generateContent"
            )
        }
        ("aws_bedrock", ProtocolId::BedrockConverse) => {
            let region = required_option(options, "region")?;
            format!("https://bedrock-runtime.{region}.amazonaws.com/model/{{model}}/converse")
        }
        ("ollama", ProtocolId::OpenAiChat) => {
            "http://localhost:11434/v1/chat/completions".to_owned()
        }
        ("lmstudio", ProtocolId::OpenAiChat) => {
            "http://localhost:1234/v1/chat/completions".to_owned()
        }
        _ => {
            return Err(ResolveError::new(
                "base_url",
                format!(
                    "no fixed endpoint for vendor `{vendor}` and protocol `{protocol}`; provide base_url"
                ),
            ));
        }
    };
    Ok(endpoint)
}

fn required_option<'a>(
    options: &'a BTreeMap<String, String>,
    key: &str,
) -> Result<&'a str, ResolveError> {
    options
        .get(key)
        .map(String::as_str)
        .ok_or_else(|| ResolveError::new(format!("options.{key}"), format!("{key} is required")))
}

fn azure_endpoint(
    base_url: &str,
    options: &BTreeMap<String, String>,
    path: &str,
) -> Result<String, ResolveError> {
    let deployment = required_option(options, "deployment")?;
    let api_version = required_option(options, "api_version")?;
    let base_url = base_url.trim_end_matches('/');
    if base_url.ends_with("/openai/deployments") || base_url.contains("/openai/deployments/") {
        Ok(format!(
            "{base_url}/{deployment}/{path}?api-version={api_version}"
        ))
    } else {
        Ok(format!(
            "{base_url}/openai/deployments/{deployment}/{path}?api-version={api_version}"
        ))
    }
}

fn vertex_endpoint(
    base_url: &str,
    options: &BTreeMap<String, String>,
) -> Result<String, ResolveError> {
    let project = required_option(options, "project")?;
    let location = required_option(options, "location")?;
    let base_url = base_url.trim_end_matches('/');
    Ok(format!(
        "{base_url}/projects/{project}/locations/{location}/publishers/google/models/{{model}}:generateContent"
    ))
}

fn validate_headers(
    headers: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, ResolveError> {
    const FORBIDDEN: &[&str] = &[
        "authorization",
        "proxy-authorization",
        "x-api-key",
        "api-key",
        "x-goog-api-key",
        "x-amz-date",
        "x-amz-security-token",
        "x-amz-content-sha256",
        "cookie",
        "set-cookie",
    ];
    let mut validated = BTreeMap::new();
    let mut seen = std::collections::BTreeSet::new();
    for (name, value) in headers {
        let lower = name.to_ascii_lowercase();
        if !seen.insert(lower.clone()) {
            return Err(ResolveError::new(
                format!("headers.{name}"),
                "header name duplicates another header (case-insensitive)",
            ));
        }
        if FORBIDDEN.contains(&lower.as_str()) {
            return Err(ResolveError::new(
                format!("headers.{name}"),
                "authentication headers cannot be overridden",
            ));
        }
        if name.is_empty()
            || name.len() > 128
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
            || name.starts_with('-')
        {
            return Err(ResolveError::new(
                format!("headers.{name}"),
                "header name is invalid",
            ));
        }
        if value.len() > 4096 || value.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
            return Err(ResolveError::new(
                format!("headers.{name}"),
                "header value is invalid",
            ));
        }
        validated.insert(name.clone(), value.clone());
    }
    Ok(validated)
}

/// 用解析结果构建适配器实例；凭据通过 `lookup` 注入，不在配置对象中保存。
pub fn build_provider(
    resolved: &ResolvedProviderConfig,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Arc<dyn Provider>, ProviderError> {
    let region = resolved.options.get("region").cloned();
    let lookup_with_region = |name: &str| -> Option<String> {
        if name == "AWS_REGION" {
            return region.clone().or_else(|| lookup(name));
        }
        lookup(name)
    };
    let auth = ProviderAuth::load(
        resolved.auth,
        resolved.credential_env.as_deref(),
        &lookup_with_region,
    )?;
    let headers = resolved.headers.clone();
    let vendor = resolved.vendor.clone();
    let endpoint = resolved.endpoint.clone();
    let provider: Arc<dyn Provider> = match resolved.protocol {
        ProtocolId::Anthropic => Arc::new(AnthropicProvider::build_configured(
            endpoint, auth, headers, vendor,
        )?),
        ProtocolId::OpenAiChat => {
            let config = match vendor.as_str() {
                "openai" | "azure_openai" => OpenAiCompatConfig::OPENAI,
                "deepseek" => OpenAiCompatConfig::DEEPSEEK,
                _ => OpenAiCompatConfig::COMPAT,
            };
            Arc::new(OpenAiChatProvider::build_configured(
                endpoint, auth, headers, config, vendor,
            )?)
        }
        ProtocolId::OpenAiResponses => Arc::new(OpenAiResponsesProvider::build_configured(
            endpoint, auth, headers, vendor,
        )?),
        ProtocolId::Gemini => Arc::new(GeminiProvider::build_configured(
            endpoint, auth, headers, vendor,
        )?),
        ProtocolId::BedrockConverse => Arc::new(BedrockConverseProvider::build_configured(
            endpoint, auth, headers, vendor,
        )?),
    };
    Ok(provider)
}

pub fn missing_credential_error() -> ProviderError {
    ProviderError::new(ProviderErrorKind::MissingCredential, None)
}

#[cfg(test)]
mod tests {
    #![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
    use super::*;

    fn input(vendor: Option<&str>, protocol: Option<&str>) -> ProviderConfigInput {
        ProviderConfigInput {
            vendor: vendor.map(str::to_owned),
            protocol: protocol.map(str::to_owned),
            base_url: None,
            auth: None,
            credential_env: None,
            options: BTreeMap::new(),
            headers: BTreeMap::new(),
        }
    }

    #[test]
    fn vertex_requires_bearer() {
        let mut cfg = input(Some("vertex"), None);
        cfg.options
            .insert("project".to_owned(), "my-project".to_owned());
        cfg.options
            .insert("location".to_owned(), "us-central1".to_owned());
        cfg.auth = Some("x_goog_api_key".to_owned());
        let err = resolve_provider_config(&cfg).expect_err("must reject");
        assert_eq!(err.field, "auth");

        cfg.auth = None;
        let resolved = resolve_provider_config(&cfg).expect("default bearer");
        assert_eq!(resolved.auth, AuthMode::Bearer);
    }

    #[test]
    fn preset_alias_resolves_canonical_vendor() {
        let resolved = resolve_provider_config(&input(Some("gemini"), None)).expect("gemini alias");
        assert_eq!(resolved.vendor.as_str(), "google");
        assert_eq!(resolved.protocol, ProtocolId::Gemini);
    }

    #[test]
    fn legacy_openai_compatible_defaults() {
        let mut cfg = input(Some("openai-compatible"), None);
        cfg.base_url = Some("https://gateway.example.com/v1".to_owned());
        let resolved = resolve_provider_config(&cfg).expect("legacy vendor");
        assert_eq!(resolved.vendor.as_str(), "custom");
        assert_eq!(resolved.protocol, ProtocolId::OpenAiChat);
        assert_eq!(resolved.auth, AuthMode::None);
        assert_eq!(
            resolved.endpoint,
            "https://gateway.example.com/v1/chat/completions"
        );

        let mut cfg = input(None, Some("openai-compatible"));
        cfg.base_url = Some("https://gateway.example.com/v1".to_owned());
        let resolved = resolve_provider_config(&cfg).expect("legacy protocol");
        assert_eq!(resolved.vendor.as_str(), "custom");
        assert_eq!(resolved.auth, AuthMode::None);

        let cfg = input(Some("openai-compatible"), None);
        assert!(resolve_provider_config(&cfg).is_err());
    }

    #[test]
    fn full_endpoint_is_not_duplicated() {
        let mut cfg = input(Some("openai"), Some("openai_chat"));
        cfg.credential_env = Some("OPENAI_API_KEY".to_owned());
        cfg.base_url = Some("https://gateway.example.com/v1/chat/completions".to_owned());
        let resolved = resolve_provider_config(&cfg).expect("chat");
        assert_eq!(
            resolved.endpoint,
            "https://gateway.example.com/v1/chat/completions"
        );

        let mut cfg = input(Some("openai"), Some("openai_responses"));
        cfg.credential_env = Some("OPENAI_API_KEY".to_owned());
        cfg.base_url = Some("https://gateway.example.com/v1/responses".to_owned());
        let resolved = resolve_provider_config(&cfg).expect("responses");
        assert_eq!(
            resolved.endpoint,
            "https://gateway.example.com/v1/responses"
        );
    }

    #[test]
    fn headers_reject_case_insensitive_duplicates() {
        let mut cfg = input(Some("openai"), None);
        cfg.headers.insert("X-Team".to_owned(), "a".to_owned());
        cfg.headers.insert("x-team".to_owned(), "b".to_owned());
        let err = resolve_provider_config(&cfg).expect_err("duplicate");
        assert!(err.field.starts_with("headers."));
    }
}
