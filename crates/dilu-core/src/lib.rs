pub mod activity;
pub mod agent;
pub mod approval;
pub mod audit;
pub mod compression;
pub mod docs_gen;
pub mod events;
pub mod fsutil;
pub mod hooks;
pub mod instructions;
pub mod memory;
pub mod plugins;
pub mod sink;
pub mod skills;
pub mod symbol;
pub mod syntax;
pub mod task_budget;
pub mod tools;
pub mod trace;
pub mod usage;
pub mod user_question;
pub(crate) mod virtual_tools;

use std::collections::{BTreeMap, BTreeSet};

use crate::plugins::NativePlugin;
use serde_json::Value;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub role: Role,
    pub content: String,
    pub attachments: Vec<ImageAttachment>,
    pub tool_calls: Vec<ToolCall>,
    pub tool_call_id: Option<String>,
}

/// 图片输入限制：格式按字节识别，不信任扩展名。
pub const IMAGE_MAX_COUNT: usize = 10;
pub const IMAGE_MAX_BYTES: usize = 5 * 1024 * 1024;
pub const IMAGE_MAX_TOTAL_BYTES: usize = 20 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageAttachment {
    pub media_type: String,
    pub name: Option<String>,
    pub data: std::sync::Arc<[u8]>,
}

impl ImageAttachment {
    pub fn from_bytes(
        media_type: impl Into<String>,
        name: Option<String>,
        data: impl Into<std::sync::Arc<[u8]>>,
    ) -> Self {
        Self {
            media_type: media_type.into(),
            name,
            data: data.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserInput {
    pub text: String,
    pub attachments: Vec<ImageAttachment>,
}

impl UserInput {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            attachments: Vec::new(),
        }
    }

    pub fn new(text: impl Into<String>, attachments: Vec<ImageAttachment>) -> Self {
        Self {
            text: text.into(),
            attachments,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.attachments.is_empty()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageError {
    UnsupportedFormat,
    TooMany,
    TooLarge,
    TotalTooLarge,
    Empty,
    InvalidBase64,
}

impl std::fmt::Display for ImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::UnsupportedFormat => "unsupported image format",
            Self::TooMany => "too many image attachments",
            Self::TooLarge => "image attachment exceeds size limit",
            Self::TotalTooLarge => "image attachments exceed total size limit",
            Self::Empty => "image attachment is empty",
            Self::InvalidBase64 => "image attachment is not valid base64",
        })
    }
}
impl std::error::Error for ImageError {}

pub fn detect_image_media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

pub fn is_supported_image_media_type(media_type: &str) -> bool {
    matches!(
        media_type,
        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
    )
}

pub fn validate_image_attachments(attachments: &[ImageAttachment]) -> Result<(), ImageError> {
    if attachments.len() > IMAGE_MAX_COUNT {
        return Err(ImageError::TooMany);
    }
    let mut total = 0usize;
    for attachment in attachments {
        if attachment.data.is_empty() {
            return Err(ImageError::Empty);
        }
        if attachment.data.len() > IMAGE_MAX_BYTES {
            return Err(ImageError::TooLarge);
        }
        if !is_supported_image_media_type(&attachment.media_type)
            || detect_image_media_type(&attachment.data) != Some(attachment.media_type.as_str())
        {
            return Err(ImageError::UnsupportedFormat);
        }
        total = total
            .checked_add(attachment.data.len())
            .ok_or(ImageError::TotalTooLarge)?;
        if total > IMAGE_MAX_TOTAL_BYTES {
            return Err(ImageError::TotalTooLarge);
        }
    }
    Ok(())
}

pub fn base64_encode_image(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        output.push(TABLE[usize::from(first >> 2)] as char);
        output.push(TABLE[usize::from(((first & 0x03) << 4) | (second >> 4))] as char);
        if chunk.len() > 1 {
            output.push(TABLE[usize::from(((second & 0x0f) << 2) | (third >> 6))] as char);
        } else {
            output.push('=');
        }
        if chunk.len() > 2 {
            output.push(TABLE[usize::from(third & 0x3f)] as char);
        } else {
            output.push('=');
        }
    }
    output
}

pub fn base64_decode_image(text: &str) -> Result<Vec<u8>, ImageError> {
    if !text.len().is_multiple_of(4) {
        return Err(ImageError::InvalidBase64);
    }
    let mut output = Vec::with_capacity(text.len() / 4 * 3);
    let value = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let bytes = text.as_bytes();
    for (index, chunk) in bytes.chunks(4).enumerate() {
        let last = index + 1 == bytes.len() / 4;
        let a = value(chunk[0]).ok_or(ImageError::InvalidBase64)?;
        let b = value(chunk[1]).ok_or(ImageError::InvalidBase64)?;
        let c = if chunk[2] == b'=' {
            if !last || chunk[3] != b'=' {
                return Err(ImageError::InvalidBase64);
            }
            None
        } else {
            Some(value(chunk[2]).ok_or(ImageError::InvalidBase64)?)
        };
        let d = if chunk[3] == b'=' {
            if !last {
                return Err(ImageError::InvalidBase64);
            }
            None
        } else {
            Some(value(chunk[3]).ok_or(ImageError::InvalidBase64)?)
        };
        output.push((a << 2) | (b >> 4));
        if let Some(c) = c {
            output.push((b << 4) | (c >> 2));
            if let Some(d) = d {
                output.push((c << 6) | d);
            }
        } else if d.is_some() {
            return Err(ImageError::InvalidBase64);
        }
    }
    Ok(output)
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
    /// 提供方私有元数据（如 Gemini 的 thoughtSignature），多轮回传时原样透传，
    /// 其他提供方忽略。不参与 PartialEq 语义比较的除外——这里参与，签名为空时 None。
    pub provider_metadata: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolDefinition>,
    pub max_output_tokens: Option<u32>,
    pub temperature: Option<f32>,
}

/// 归一化用量（ADR-0004：计量归一化，四协议原文口径不外泄）：
/// `input_tokens` 是全部输入 token（含缓存命中/写入，与 OpenAI/Gemini 的
/// prompt 语义对齐）；Anthropic 的 base `input_tokens` 不含缓存，直连层
/// 加总缓存读/写后归一。所有明细字段都是上述总数的子集，不重复计费；
/// 厂商响应缺字段时保持 None（不猜），显式零保留 Some(0)。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: Option<u64>,
    pub cache_creation_tokens: Option<u64>,
    pub cache_write_1h_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    /// provider 直接回报的官方费用（微美元）；多数厂商不提供，保持 None。
    pub reported_cost_microusd: Option<u64>,
}

impl TokenUsage {
    /// 校验子集不变量与溢出。异常响应必须转成协议错误，不截断或饱和。
    pub fn validate(&self) -> Result<(), UsageValidationError> {
        if let (Some(read), Some(write)) = (self.cache_read_tokens, self.cache_creation_tokens) {
            let cached = read
                .checked_add(write)
                .ok_or(UsageValidationError::Overflow)?;
            if cached > self.input_tokens {
                return Err(UsageValidationError::CacheExceedsInput);
            }
        } else if let Some(read) = self.cache_read_tokens
            && read > self.input_tokens
        {
            return Err(UsageValidationError::CacheExceedsInput);
        } else if let Some(write) = self.cache_creation_tokens
            && write > self.input_tokens
        {
            return Err(UsageValidationError::CacheExceedsInput);
        }
        if let Some(write_1h) = self.cache_write_1h_tokens {
            let write = self
                .cache_creation_tokens
                .ok_or(UsageValidationError::OneHourWriteWithoutWrite)?;
            if write_1h > write {
                return Err(UsageValidationError::OneHourWriteExceedsWrite);
            }
        }
        if let Some(reasoning) = self.reasoning_tokens
            && reasoning > self.output_tokens
        {
            return Err(UsageValidationError::ReasoningExceedsOutput);
        }
        self.input_tokens
            .checked_add(self.output_tokens)
            .ok_or(UsageValidationError::Overflow)?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UsageValidationError {
    Overflow,
    CacheExceedsInput,
    OneHourWriteWithoutWrite,
    OneHourWriteExceedsWrite,
    ReasoningExceedsOutput,
}

impl std::fmt::Display for UsageValidationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Overflow => "usage token total overflowed",
            Self::CacheExceedsInput => "cache tokens exceed input tokens",
            Self::OneHourWriteWithoutWrite => {
                "one-hour cache write reported without total cache write"
            }
            Self::OneHourWriteExceedsWrite => "one-hour cache write exceeds total cache write",
            Self::ReasoningExceedsOutput => "reasoning tokens exceed output tokens",
        })
    }
}

impl std::error::Error for UsageValidationError {}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelResponse {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Option<TokenUsage>,
}

/// 供应商标识：规范化小写 slug（例如 `openai`、`google`、`qwen`、自定义 `my-gateway`）。
/// 协议与供应商解耦，供应商不再用封闭枚举表达。
#[derive(
    Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct VendorId(String);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidVendorId;

impl std::fmt::Display for InvalidVendorId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("vendor must match [a-z0-9][a-z0-9_-]*")
    }
}
impl std::error::Error for InvalidVendorId {}

/// 把旧配置/旧事件中的供应商别名规范化为规范 slug。
pub fn canonical_vendor_alias(raw: &str) -> String {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "gemini" => "google".to_owned(),
        "dashscope" => "qwen".to_owned(),
        "zai" | "glm" => "zhipu".to_owned(),
        "kimi" => "moonshot".to_owned(),
        "ark" => "volcengine".to_owned(),
        "openai-compatible" | "openai_compatible" | "custom" => "custom".to_owned(),
        "google-vertex" | "google_vertex" => "vertex".to_owned(),
        "bedrock" => "aws_bedrock".to_owned(),
        _ => normalized,
    }
}

impl VendorId {
    /// 校验并规范化供应商 slug（含旧别名映射）。
    pub fn parse(raw: &str) -> Result<Self, InvalidVendorId> {
        let raw = raw.trim().to_ascii_lowercase();
        if !valid_vendor_slug(&raw) {
            return Err(InvalidVendorId);
        }
        Ok(Self(canonical_vendor_alias(&raw)))
    }

    /// 仅用于内部可信常量；仍需满足 slug 形状，非法时退回 `custom` 以免 panic。
    pub fn from_static(slug: &'static str) -> Self {
        let normalized = canonical_vendor_alias(slug);
        if valid_vendor_slug(&normalized) {
            Self(normalized)
        } else {
            Self("custom".to_owned())
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for VendorId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

fn valid_vendor_slug(value: &str) -> bool {
    let mut bytes = value.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes.all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-'
    })
}

/// 线协议身份（有限枚举），与供应商解耦。
#[derive(
    Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolId {
    Anthropic,
    OpenAiChat,
    OpenAiResponses,
    Gemini,
    BedrockConverse,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnknownProtocol;

impl std::fmt::Display for UnknownProtocol {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("unknown provider protocol")
    }
}
impl std::error::Error for UnknownProtocol {}

impl ProtocolId {
    pub fn parse(raw: &str) -> Result<Self, UnknownProtocol> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "anthropic" | "anthropic-messages" | "anthropic_messages" => Ok(Self::Anthropic),
            "openai_chat" | "openai-chat" | "openai-compatible" | "openai_compatible" => {
                Ok(Self::OpenAiChat)
            }
            "openai_responses" | "openai-responses" => Ok(Self::OpenAiResponses),
            "gemini" => Ok(Self::Gemini),
            "bedrock_converse" | "bedrock-converse" => Ok(Self::BedrockConverse),
            _ => Err(UnknownProtocol),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAiChat => "openai_chat",
            Self::OpenAiResponses => "openai_responses",
            Self::Gemini => "gemini",
            Self::BedrockConverse => "bedrock_converse",
        }
    }

    /// 协议默认认证模式（显式配置或预设可覆盖）。
    #[must_use]
    pub const fn default_auth(self) -> AuthMode {
        match self {
            Self::Anthropic => AuthMode::XApiKey,
            Self::OpenAiChat | Self::OpenAiResponses => AuthMode::Bearer,
            Self::Gemini => AuthMode::XGoogApiKey,
            Self::BedrockConverse => AuthMode::BedrockSigv4,
        }
    }
}

impl std::fmt::Display for ProtocolId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// 认证模式：认证头形状固定，由适配器/HTTP 层统一生成。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    Bearer,
    XApiKey,
    ApiKey,
    XGoogApiKey,
    BedrockSigv4,
    BedrockBearer,
    None,
}

impl AuthMode {
    pub fn parse(raw: &str) -> Result<Self, UnknownAuthMode> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bearer" => Ok(Self::Bearer),
            "x_api_key" | "x-api-key" => Ok(Self::XApiKey),
            "api_key" | "api-key" => Ok(Self::ApiKey),
            "x_goog_api_key" | "x-goog-api-key" => Ok(Self::XGoogApiKey),
            "bedrock_sigv4" | "bedrock-sigv4" => Ok(Self::BedrockSigv4),
            "bedrock_bearer" | "bedrock-bearer" => Ok(Self::BedrockBearer),
            "none" => Ok(Self::None),
            _ => Err(UnknownAuthMode),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bearer => "bearer",
            Self::XApiKey => "x_api_key",
            Self::ApiKey => "api_key",
            Self::XGoogApiKey => "x_goog_api_key",
            Self::BedrockSigv4 => "bedrock_sigv4",
            Self::BedrockBearer => "bedrock_bearer",
            Self::None => "none",
        }
    }

    /// 该认证模式是否可与给定协议搭配。
    #[must_use]
    pub const fn supports_protocol(self, protocol: ProtocolId) -> bool {
        match self {
            Self::Bearer | Self::None => !matches!(protocol, ProtocolId::BedrockConverse),
            Self::XApiKey => matches!(protocol, ProtocolId::Anthropic),
            Self::ApiKey => matches!(
                protocol,
                ProtocolId::OpenAiChat | ProtocolId::OpenAiResponses
            ),
            Self::XGoogApiKey => matches!(protocol, ProtocolId::Gemini),
            Self::BedrockSigv4 | Self::BedrockBearer => {
                matches!(protocol, ProtocolId::BedrockConverse)
            }
        }
    }
}

impl std::fmt::Display for AuthMode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnknownAuthMode;

impl std::fmt::Display for UnknownAuthMode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("unknown authentication mode")
    }
}
impl std::error::Error for UnknownAuthMode {}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum ModelCapability {
    ToolCalls,
    ImageInput,
}

/// 用户配置对单个模型的元数据覆盖（配置驱动模型能力；未设置字段沿用目录值）。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModelMetadataOverride {
    pub image_input: Option<bool>,
    pub context_window: Option<u32>,
}

impl ModelMetadataOverride {
    pub fn apply_to(&self, metadata: &mut ModelMetadata) {
        if let Some(enabled) = self.image_input {
            if enabled {
                metadata
                    .capabilities
                    .get_or_insert_with(BTreeSet::new)
                    .insert(ModelCapability::ImageInput);
            } else if let Some(capabilities) = metadata.capabilities.as_mut() {
                capabilities.remove(&ModelCapability::ImageInput);
            }
        }
        if let Some(window) = self.context_window {
            metadata.context_window = Some(window);
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModelMetadata {
    pub capabilities: Option<BTreeSet<ModelCapability>>,
    pub context_window: Option<u32>,
    /// 厂商窗口口径；未说明时使用 `Unspecified`，不能冒充仅输入口径。
    pub context_window_scope: Option<crate::usage::ContextWindowScope>,
    /// 厂商模型资料出处与核验日期（随窗口一并展示可信度）。
    pub context_window_source: Option<&'static str>,
    pub context_window_verified_at: Option<&'static str>,
    pub input_price_microusd_per_million: Option<u64>,
    pub output_price_microusd_per_million: Option<u64>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModelRegistry {
    models: BTreeMap<(VendorId, String), ModelMetadata>,
}

impl ModelRegistry {
    pub fn register(
        &mut self,
        provider: &VendorId,
        model: impl Into<String>,
        metadata: ModelMetadata,
    ) -> Option<ModelMetadata> {
        self.models
            .insert((provider.clone(), model.into()), metadata)
    }

    pub fn get(&self, provider: &VendorId, model: &str) -> Option<&ModelMetadata> {
        self.models.get(&(provider.clone(), model.to_owned()))
    }

    pub fn validate_request(
        &self,
        provider: &VendorId,
        request: &ModelRequest,
    ) -> Result<(), ProviderError> {
        let has_images = request
            .messages
            .iter()
            .any(|message| !message.attachments.is_empty());
        if has_images {
            let Some(capabilities) = self
                .get(provider, &request.model)
                .and_then(|metadata| metadata.capabilities.as_ref())
            else {
                return Err(ProviderError::new(
                    ProviderErrorKind::UnsupportedCapability,
                    None,
                ));
            };
            if !capabilities.contains(&ModelCapability::ImageInput) {
                return Err(ProviderError::new(
                    ProviderErrorKind::UnsupportedCapability,
                    None,
                ));
            }
        }
        let Some(metadata) = self.get(provider, &request.model) else {
            return Ok(());
        };
        let Some(capabilities) = &metadata.capabilities else {
            return Ok(());
        };
        if !request.tools.is_empty() && !capabilities.contains(&ModelCapability::ToolCalls) {
            return Err(ProviderError::new(
                ProviderErrorKind::UnsupportedCapability,
                None,
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderErrorKind {
    HttpStatus,
    Transport,
    /// 整体/分相位超时（P2 细分）：与 DNS/TLS 等传输失败分开，上层按类
    /// 分流（重试策略只重试超时类；超时通常值得重试，连接被拒不值得）。
    Timeout,
    InvalidResponse,
    UnsupportedCapability,
    MissingCredential,
    InvalidEndpoint,
    ResponseTooLarge,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderError {
    pub kind: ProviderErrorKind,
    pub status: Option<u16>,
}

impl ProviderError {
    #[must_use]
    pub const fn new(kind: ProviderErrorKind, status: Option<u16>) -> Self {
        Self { kind, status }
    }
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.kind, self.status) {
            (ProviderErrorKind::HttpStatus, Some(status)) => {
                write!(formatter, "provider returned HTTP status {status}")
            }
            (ProviderErrorKind::HttpStatus, None) => {
                formatter.write_str("provider returned an HTTP error")
            }
            (ProviderErrorKind::Transport, _) => formatter.write_str("provider transport failed"),
            (ProviderErrorKind::Timeout, _) => formatter.write_str("provider request timed out"),
            (ProviderErrorKind::InvalidResponse, _) => {
                formatter.write_str("provider response was invalid")
            }
            (ProviderErrorKind::UnsupportedCapability, _) => {
                formatter.write_str("provider does not support the requested capability")
            }
            (ProviderErrorKind::MissingCredential, _) => {
                formatter.write_str("provider credential is missing")
            }
            (ProviderErrorKind::InvalidEndpoint, _) => {
                formatter.write_str("provider endpoint is not permitted")
            }
            (ProviderErrorKind::ResponseTooLarge, _) => {
                formatter.write_str("provider response exceeded the size limit")
            }
        }
    }
}

impl std::error::Error for ProviderError {}

/// 零工具单发调用（收敛J/P3）：三处手工组装（btw 视图、AI 代审、摘要）
/// 共一形状，不再各自拼 `ModelRequest`。messages 由调用方组装（btw 是
/// 多消息视图，其余为单条 prompt）。
pub fn complete_oneshot(
    provider: &dyn Provider,
    model: &str,
    messages: Vec<Message>,
    max_output_tokens: Option<u32>,
) -> Result<String, ProviderError> {
    provider
        .complete(&ModelRequest {
            model: model.to_owned(),
            messages,
            tools: Vec::new(),
            max_output_tokens,
            temperature: None,
        })
        .map(|response| response.text)
}

pub trait Provider: NativePlugin + Send + Sync {
    /// 规范供应商 slug；协议与供应商独立，不能把协议当供应商展示。
    fn vendor(&self) -> &VendorId;
    /// 实际使用的线协议适配器身份。
    fn protocol(&self) -> ProtocolId;
    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError>;
    fn metadata(&self, model: &str) -> ModelMetadata;

    /// 供应商内置默认模型；没有默认模型时返回 None，由配置显式指定。
    fn default_model(&self) -> Option<&'static str> {
        None
    }

    /// 基于请求实际计费条件与 provider usage 返回费用；默认未知。
    fn cost_summary(
        &self,
        _model: &str,
        _usage: Option<&usage::UsageRecord>,
        _conditions: &usage::BillingConditions,
    ) -> Option<usage::CostSummary> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn model_metadata_defaults_to_unknown() {
        let metadata = ModelMetadata::default();

        assert!(metadata.capabilities.is_none());
        assert!(metadata.context_window.is_none());
        assert!(metadata.input_price_microusd_per_million.is_none());
        assert!(metadata.output_price_microusd_per_million.is_none());
    }

    fn request_with_tool() -> ModelRequest {
        ModelRequest {
            model: "model-x".to_owned(),
            messages: Vec::new(),
            tools: vec![ToolDefinition {
                name: "read_file".to_owned(),
                description: "Read a file".to_owned(),
                input_schema: json!({"type": "object"}),
            }],
            max_output_tokens: None,
            temperature: None,
        }
    }

    #[test]
    fn model_registry_keeps_registered_metadata() {
        let metadata = ModelMetadata::default();
        let mut registry = ModelRegistry::default();
        registry.register(
            &VendorId::from_static("anthropic"),
            "model-x",
            metadata.clone(),
        );

        assert_eq!(
            registry.get(&VendorId::from_static("anthropic"), "model-x"),
            Some(&metadata)
        );
    }

    #[test]
    fn model_registry_rejects_known_unsupported_tool_calls() {
        let metadata = ModelMetadata {
            capabilities: Some(BTreeSet::new()),
            ..ModelMetadata::default()
        };
        let mut registry = ModelRegistry::default();
        registry.register(&VendorId::from_static("anthropic"), "model-x", metadata);

        let result =
            registry.validate_request(&VendorId::from_static("anthropic"), &request_with_tool());

        assert!(matches!(
            result,
            Err(error) if error.kind == ProviderErrorKind::UnsupportedCapability
        ));
    }

    #[test]
    fn unknown_capabilities_are_not_reported_as_unsupported() {
        let mut registry = ModelRegistry::default();
        registry.register(
            &VendorId::from_static("anthropic"),
            "model-x",
            ModelMetadata::default(),
        );

        assert!(
            registry
                .validate_request(&VendorId::from_static("anthropic"), &request_with_tool())
                .is_ok()
        );
    }

    #[test]
    fn provider_error_exposes_only_category_and_status() {
        let error = ProviderError::new(ProviderErrorKind::HttpStatus, Some(401));

        assert_eq!(error.kind, ProviderErrorKind::HttpStatus);
        assert_eq!(error.status, Some(401));
        assert_eq!(error.to_string(), "provider returned HTTP status 401");
    }

    fn png_attachment(extra: usize) -> ImageAttachment {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.resize(bytes.len() + extra, 0);
        ImageAttachment::from_bytes("image/png", Some("a.png".to_string()), bytes)
    }

    #[test]
    fn image_attachments_accept_supported_formats_in_order() {
        let png = png_attachment(0);
        let jpeg = ImageAttachment::from_bytes("image/jpeg", None, vec![0xff, 0xd8, 0xff, 0xe0]);
        let gif = ImageAttachment::from_bytes("image/gif", None, b"GIF89a".to_vec());
        let webp =
            ImageAttachment::from_bytes("image/webp", None, b"RIFF\x00\x00\x00\x00WEBP".to_vec());
        let attachments = vec![png.clone(), jpeg.clone(), gif.clone(), webp.clone()];
        assert_eq!(validate_image_attachments(&attachments), Ok(()));
        assert_eq!(attachments[0].media_type, "image/png");
        assert_eq!(attachments[1].media_type, "image/jpeg");
        assert_eq!(attachments[2].media_type, "image/gif");
        assert_eq!(attachments[3].media_type, "image/webp");
    }

    #[test]
    fn image_attachments_reject_invalid_empty_and_mismatched_formats() {
        assert_eq!(
            validate_image_attachments(&[ImageAttachment::from_bytes(
                "image/png",
                None,
                Vec::new()
            )]),
            Err(ImageError::Empty)
        );
        assert_eq!(
            validate_image_attachments(&[ImageAttachment::from_bytes(
                "image/png",
                None,
                b"not an image".to_vec()
            )]),
            Err(ImageError::UnsupportedFormat)
        );
        assert_eq!(
            validate_image_attachments(&[ImageAttachment::from_bytes(
                "image/jpeg",
                None,
                b"\x89PNG\r\n\x1a\n".to_vec()
            )]),
            Err(ImageError::UnsupportedFormat)
        );
        assert_eq!(
            validate_image_attachments(&[ImageAttachment::from_bytes(
                "image/bmp",
                None,
                b"BM".to_vec()
            )]),
            Err(ImageError::UnsupportedFormat)
        );
    }

    #[test]
    fn image_attachments_enforce_count_and_size_limits() {
        let ten = vec![png_attachment(0); IMAGE_MAX_COUNT];
        assert_eq!(validate_image_attachments(&ten), Ok(()));
        let eleven = vec![png_attachment(0); IMAGE_MAX_COUNT + 1];
        assert_eq!(
            validate_image_attachments(&eleven),
            Err(ImageError::TooMany)
        );

        let single_too_large = png_attachment(IMAGE_MAX_BYTES);
        assert_eq!(
            validate_image_attachments(&[single_too_large]),
            Err(ImageError::TooLarge)
        );

        let mut total = Vec::new();
        let each = (IMAGE_MAX_BYTES - 8) / 4;
        for _ in 0..4 {
            total.push(png_attachment(each));
        }
        // 4 * (8 + each) 仍在 20 MiB 内，再加一张 PNG 头会超过总量限制。
        total.push(png_attachment(0));
        assert_eq!(validate_image_attachments(&total), Ok(()));
        total.push(png_attachment(0));
        // 5 张约 5 MiB + 1 张仍可能未超过 20 MiB，改用 5 张整图。
        let five_full = vec![png_attachment(IMAGE_MAX_BYTES - 8); 5];
        assert_eq!(
            validate_image_attachments(&five_full),
            Err(ImageError::TotalTooLarge)
        );
    }

    fn request_with_image() -> ModelRequest {
        ModelRequest {
            model: "model-x".to_owned(),
            messages: vec![Message {
                role: Role::User,
                content: "look".to_owned(),
                attachments: vec![png_attachment(0)],
                tool_calls: Vec::new(),
                tool_call_id: None,
            }],
            tools: Vec::new(),
            max_output_tokens: None,
            temperature: None,
        }
    }

    #[test]
    fn image_request_requires_explicit_image_capability() {
        let request = request_with_image();
        let mut unknown = ModelRegistry::default();
        unknown.register(
            &VendorId::from_static("anthropic"),
            "model-x",
            ModelMetadata::default(),
        );
        assert!(matches!(
            unknown.validate_request(&VendorId::from_static("anthropic"), &request),
            Err(error) if error.kind == ProviderErrorKind::UnsupportedCapability
        ));

        let mut without = ModelRegistry::default();
        without.register(
            &VendorId::from_static("anthropic"),
            "model-x",
            ModelMetadata {
                capabilities: Some(BTreeSet::new()),
                ..ModelMetadata::default()
            },
        );
        assert!(matches!(
            without.validate_request(&VendorId::from_static("anthropic"), &request),
            Err(error) if error.kind == ProviderErrorKind::UnsupportedCapability
        ));

        let mut with = ModelRegistry::default();
        let mut capabilities = BTreeSet::new();
        capabilities.insert(ModelCapability::ImageInput);
        with.register(
            &VendorId::from_static("anthropic"),
            "model-x",
            ModelMetadata {
                capabilities: Some(capabilities),
                ..ModelMetadata::default()
            },
        );
        assert!(
            with.validate_request(&VendorId::from_static("anthropic"), &request)
                .is_ok()
        );
    }

    #[test]
    fn text_request_stays_allowed_when_image_capability_is_unknown() {
        let request = ModelRequest {
            messages: vec![Message {
                role: Role::User,
                content: "hello".to_owned(),
                attachments: Vec::new(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            }],
            ..request_with_tool()
        };
        let mut registry = ModelRegistry::default();
        registry.register(
            &VendorId::from_static("anthropic"),
            "model-x",
            ModelMetadata::default(),
        );
        assert!(
            registry
                .validate_request(&VendorId::from_static("anthropic"), &request)
                .is_ok()
        );
    }

    #[test]
    fn image_base64_roundtrip_is_standard_and_rejects_invalid_input() {
        let bytes = b"\x89PNG\r\n\x1a\nhello";
        let encoded = base64_encode_image(bytes);
        assert_eq!(base64_decode_image(&encoded).as_deref(), Ok(&bytes[..]));
        assert_eq!(base64_decode_image("@@@"), Err(ImageError::InvalidBase64));
    }

    #[test]
    fn model_response_preserves_tool_call_arguments() {
        let response = ModelResponse {
            text: String::new(),
            tool_calls: vec![ToolCall {
                id: "call-1".to_owned(),
                name: "edit_file".to_owned(),
                arguments: json!({"path": "src/main.rs", "line": 8}),
                provider_metadata: None,
            }],
            usage: None,
        };

        assert_eq!(
            response.tool_calls[0].arguments,
            json!({"path": "src/main.rs", "line": 8})
        );
    }
}
