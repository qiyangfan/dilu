//! 内置静态厂商模型目录：只收录官方文档明确公布窗口的常用模型。
//! 查询按 `(provider, model)` 精确匹配；alias、custom endpoint 与未登记模型
//! 返回 unknown，绝不从名称猜窗口。

use dilu_core::usage::ContextWindowScope;
use dilu_core::{ModelCapability, ModelMetadata, ProviderId};
use std::collections::BTreeSet;

const ANTHROPIC_SOURCE: &str =
    "https://platform.claude.com/docs/en/build-with-claude/context-windows";
const OPENAI_SOURCE: &str = "https://developers.openai.com/api/docs/models";
const GEMINI_SOURCE: &str = "https://ai.google.dev/gemini-api/docs/models";
const VERIFIED_AT: &str = "2026-12-29";

struct CatalogEntry {
    provider: ProviderId,
    model: &'static str,
    context_window: u32,
    scope: ContextWindowScope,
    source: &'static str,
    image_input: bool,
}

const CATALOG: &[CatalogEntry] = &[
    CatalogEntry {
        provider: ProviderId::Anthropic,
        model: "claude-sonnet-4-5-20250929",
        context_window: 200_000,
        scope: ContextWindowScope::InputOnly,
        source: ANTHROPIC_SOURCE,
        image_input: true,
    },
    CatalogEntry {
        provider: ProviderId::Anthropic,
        model: "claude-opus-4-1-20250805",
        context_window: 200_000,
        scope: ContextWindowScope::InputOnly,
        source: ANTHROPIC_SOURCE,
        image_input: true,
    },
    CatalogEntry {
        provider: ProviderId::Anthropic,
        model: "claude-haiku-4-5-20251001",
        context_window: 200_000,
        scope: ContextWindowScope::InputOnly,
        source: ANTHROPIC_SOURCE,
        image_input: true,
    },
    CatalogEntry {
        provider: ProviderId::OpenAiChat,
        model: "gpt-5",
        context_window: 400_000,
        scope: ContextWindowScope::Unspecified,
        source: OPENAI_SOURCE,
        image_input: true,
    },
    CatalogEntry {
        provider: ProviderId::OpenAiChat,
        model: "gpt-5-mini",
        context_window: 400_000,
        scope: ContextWindowScope::Unspecified,
        source: OPENAI_SOURCE,
        image_input: true,
    },
    CatalogEntry {
        provider: ProviderId::OpenAiChat,
        model: "gpt-4.1",
        context_window: 1_047_576,
        scope: ContextWindowScope::Unspecified,
        source: OPENAI_SOURCE,
        image_input: true,
    },
    CatalogEntry {
        provider: ProviderId::OpenAiChat,
        model: "gpt-4o",
        context_window: 128_000,
        scope: ContextWindowScope::Unspecified,
        source: OPENAI_SOURCE,
        image_input: true,
    },
    CatalogEntry {
        provider: ProviderId::OpenAiResponses,
        model: "gpt-5",
        context_window: 400_000,
        scope: ContextWindowScope::Unspecified,
        source: OPENAI_SOURCE,
        image_input: true,
    },
    CatalogEntry {
        provider: ProviderId::OpenAiResponses,
        model: "gpt-5-mini",
        context_window: 400_000,
        scope: ContextWindowScope::Unspecified,
        source: OPENAI_SOURCE,
        image_input: true,
    },
    CatalogEntry {
        provider: ProviderId::OpenAiResponses,
        model: "gpt-4.1",
        context_window: 1_047_576,
        scope: ContextWindowScope::Unspecified,
        source: OPENAI_SOURCE,
        image_input: true,
    },
    CatalogEntry {
        provider: ProviderId::OpenAiResponses,
        model: "gpt-4o",
        context_window: 128_000,
        scope: ContextWindowScope::Unspecified,
        source: OPENAI_SOURCE,
        image_input: true,
    },
    CatalogEntry {
        provider: ProviderId::Gemini,
        model: "gemini-3.1-pro-preview",
        context_window: 1_048_576,
        scope: ContextWindowScope::InputOnly,
        source: GEMINI_SOURCE,
        image_input: true,
    },
    CatalogEntry {
        provider: ProviderId::Gemini,
        model: "gemini-3.5-flash-lite",
        context_window: 1_048_576,
        scope: ContextWindowScope::InputOnly,
        source: GEMINI_SOURCE,
        image_input: true,
    },
];

pub fn metadata(provider: ProviderId, model: &str) -> ModelMetadata {
    CATALOG
        .iter()
        .find(|entry| entry.provider == provider && entry.model == model)
        .map(|entry| ModelMetadata {
            capabilities: Some(
                [ModelCapability::ToolCalls]
                    .into_iter()
                    .chain(entry.image_input.then_some(ModelCapability::ImageInput))
                    .collect::<BTreeSet<_>>(),
            ),
            context_window: Some(entry.context_window),
            context_window_scope: Some(entry.scope),
            context_window_source: Some(entry.source),
            context_window_verified_at: Some(VERIFIED_AT),
            ..ModelMetadata::default()
        })
        .unwrap_or_default()
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    use super::*;

    #[test]
    fn exact_match_returns_window_scope_and_source() {
        let meta = metadata(ProviderId::Anthropic, "claude-sonnet-4-5-20250929");
        assert_eq!(meta.context_window, Some(200_000));
        assert_eq!(
            meta.context_window_scope,
            Some(ContextWindowScope::InputOnly)
        );
        assert!(meta.context_window_source.unwrap().contains("claude.com"));
        assert_eq!(meta.context_window_verified_at, Some(VERIFIED_AT));
        assert!(meta.capabilities.as_ref().is_some_and(|caps| {
            caps.contains(&ModelCapability::ToolCalls)
                && caps.contains(&ModelCapability::ImageInput)
        }));

        let gemini = metadata(ProviderId::Gemini, "gemini-3.1-pro-preview");
        assert_eq!(gemini.context_window, Some(1_048_576));
        assert_eq!(
            gemini.context_window_scope,
            Some(ContextWindowScope::InputOnly)
        );
        let openai = metadata(ProviderId::OpenAiResponses, "gpt-5");
        assert_eq!(
            openai.context_window_scope,
            Some(ContextWindowScope::Unspecified)
        );
    }

    #[test]
    fn aliases_unregistered_and_custom_endpoints_stay_unknown() {
        assert_eq!(
            metadata(ProviderId::Anthropic, "claude-sonnet-latest").context_window,
            None
        );
        assert_eq!(
            metadata(ProviderId::OpenAiCompatible, "gpt-5").context_window,
            None
        );
        assert_eq!(
            metadata(ProviderId::Gemini, "gemini-unknown").context_window,
            None
        );
    }
}
