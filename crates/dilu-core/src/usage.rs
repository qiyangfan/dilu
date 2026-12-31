//! 用量观测与费用摘要：只承载 provider 回报的数值，缺失保持 unknown。
//!
//! 归一化口径见 `UsageSummary` 与 `TokenUsage` 文档；事件、trace 与 TUI
//! 共用本模块的摘要结构，避免各层重复计算缓存比例或窗口占用。

use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::events::{EventPayload, EventSubscriber, LifecycleEvent};
use crate::{ModelMetadata, TokenUsage};

/// 厂商上下文上限的口径。只有 `InputOnly` 可与请求输入比较。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextWindowScope {
    InputOnly,
    InputOutputTotal,
    Unspecified,
}

impl ContextWindowScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InputOnly => "input_only",
            Self::InputOutputTotal => "input_output_total",
            Self::Unspecified => "unspecified",
        }
    }
}

/// 服务档位；影响价格且必须由请求实际配置提供，不从响应猜。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceTier {
    Standard,
    Flex,
    Batch,
    Priority,
}

impl ServiceTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Flex => "flex",
            Self::Batch => "batch",
            Self::Priority => "priority",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheMode {
    Implicit,
    Explicit,
}

impl CacheMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Implicit => "implicit",
            Self::Explicit => "explicit",
        }
    }
}

/// 本请求可观察到的计费条件；未知条件保持 None，由价格规则判定是否可算。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BillingConditions {
    pub service_tier: Option<ServiceTier>,
    pub cache_mode: Option<CacheMode>,
    /// 请求开始时刻；时段价格只看请求开始时间。
    pub request_start_unix_seconds: Option<u64>,
    /// 当前评估时刻；用于价格条目有效期判定。
    pub evaluation_unix_seconds: Option<u64>,
    pub cache_ttl_seconds: Option<u64>,
    pub explicit_cache_storage_seconds: Option<u64>,
    pub region: Option<String>,
}

impl BillingConditions {
    /// 当前客户端不发送服务档位/缓存模式字段，按标准档与隐式缓存请求计算。
    pub fn standard_implicit(
        request_start_unix_seconds: u64,
        evaluation_unix_seconds: u64,
    ) -> Self {
        Self {
            service_tier: Some(ServiceTier::Standard),
            cache_mode: Some(CacheMode::Implicit),
            request_start_unix_seconds: Some(request_start_unix_seconds),
            evaluation_unix_seconds: Some(evaluation_unix_seconds),
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostKind {
    ProviderReported,
    LocalEstimate,
}

/// 单次请求费用摘要；金额固定为微美元整数，避免浮点累加误差。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CostSummary {
    pub amount_microusd: u64,
    pub currency: String,
    pub kind: CostKind,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<String>,
}

impl CostSummary {
    /// 展示用美元金额，保留 6 位小数。
    pub fn format_usd(&self) -> String {
        format!(
            "${}.{:06}",
            self.amount_microusd / 1_000_000,
            self.amount_microusd % 1_000_000
        )
    }
}

/// 观测层逐字段可空的用量记录：缺失字段保持 `None`，显式零保留 `Some(0)`。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UsageRecord {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub cache_write_1h_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    /// provider 直接回报的官方费用（微美元）；缺失不猜。
    pub reported_cost_microusd: Option<u64>,
}

impl UsageRecord {
    /// 从已校验的归一化 token 用量构造观测记录。
    pub fn from_token_usage(usage: &TokenUsage) -> Self {
        Self {
            input_tokens: Some(usage.input_tokens),
            output_tokens: Some(usage.output_tokens),
            cache_read_tokens: usage.cache_read_tokens,
            cache_write_tokens: usage.cache_creation_tokens,
            cache_write_1h_tokens: usage.cache_write_1h_tokens,
            reasoning_tokens: usage.reasoning_tokens,
            reported_cost_microusd: usage.reported_cost_microusd,
        }
    }

    /// 归一化 total = input + output；缺任一项或溢出时保持未知。
    pub fn total_tokens(&self) -> Option<u64> {
        self.input_tokens?.checked_add(self.output_tokens?)
    }
}

/// 单次成功 provider 请求的用量摘要（事件 / trace / TUI 共用）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_1h_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    /// `cache_read_tokens / input_tokens`；input 为零或缓存未知时为 unknown。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_ratio: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window_scope: Option<ContextWindowScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window_verified_at: Option<String>,
    /// 仅 `input_only` 口径计算；可大于 1.0，不截顶。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_window_ratio: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_duration_ms: Option<u64>,
    /// 整次请求平均输出速率（含 reasoning 的 output / 请求耗时），不是生成 TPS。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_average_output_tokens_per_second: Option<f64>,
    /// 可选费用摘要；未知时省略，绝不填零。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_summary: Option<CostSummary>,
}

impl UsageSummary {
    /// 由 provider usage、精确模型资料与请求耗时构造摘要。
    /// input/output 必须都存在且 total 不溢出，否则不生成摘要。
    pub fn from_token_usage(
        usage: &TokenUsage,
        metadata: &ModelMetadata,
        duration_ms: u64,
    ) -> Option<Self> {
        usage.validate().ok()?;
        let total_tokens = usage.input_tokens.checked_add(usage.output_tokens)?;
        let cache_read_ratio = match usage.cache_read_tokens {
            Some(cache_read) if usage.input_tokens > 0 => {
                Some(cache_read as f64 / usage.input_tokens as f64)
            }
            _ => None,
        };
        let context_window = metadata.context_window;
        let context_window_scope = metadata
            .context_window_scope
            .or_else(|| context_window.map(|_| ContextWindowScope::Unspecified));
        let input_window_ratio = match (context_window_scope, context_window) {
            (Some(ContextWindowScope::InputOnly), Some(window)) if window > 0 => {
                Some(usage.input_tokens as f64 / f64::from(window))
            }
            _ => None,
        };
        let duration = Some(duration_ms);
        let request_average_output_tokens_per_second = (duration_ms > 0)
            .then_some(usage.output_tokens as f64 / (duration_ms as f64 / 1_000.0));
        Some(Self {
            input_tokens: Some(usage.input_tokens),
            output_tokens: Some(usage.output_tokens),
            total_tokens: Some(total_tokens),
            cache_read_tokens: usage.cache_read_tokens,
            cache_write_tokens: usage.cache_creation_tokens,
            cache_write_1h_tokens: usage.cache_write_1h_tokens,
            reasoning_tokens: usage.reasoning_tokens,
            cache_read_ratio,
            context_window,
            context_window_scope,
            context_window_source: metadata.context_window_source.map(str::to_owned),
            context_window_verified_at: metadata.context_window_verified_at.map(str::to_owned),
            input_window_ratio,
            request_duration_ms: duration,
            request_average_output_tokens_per_second,
            cost_summary: None,
        })
    }

    /// 附加费用摘要；None 保持未知并省略字段。
    pub fn with_cost(mut self, cost_summary: Option<CostSummary>) -> Self {
        self.cost_summary = cost_summary;
        self
    }
}

/// 一次完成事件的用量记录；`usage` 为 None 表示 provider 未回报用量。
#[derive(Clone, Debug, PartialEq)]
pub struct UsageRequest {
    pub provider_id: Option<String>,
    /// 线协议身份；与供应商 slug 分开保存，旧事件缺失时保持 None。
    pub protocol: Option<String>,
    pub model: Option<String>,
    pub usage: Option<UsageSummary>,
}

/// 当前进程内已回报的用量汇总快照；不落会话记录，按完成顺序保留未知请求。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageSnapshot {
    pub requests: Vec<UsageRequest>,
    pub unknown_requests: usize,
}

/// 累计口径：逐字段只汇总已回报的值；全部未知或任一步溢出时字段保持 None。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageTotals {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub cache_write_1h_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    /// 全部请求均为已知 USD 费用时的合计微美元；任一请求未知或币种混杂即 None。
    pub cost_microusd: Option<u64>,
}

impl UsageTotals {
    pub fn from_requests(requests: &[UsageRequest]) -> Self {
        // None = 尚未见值，Some(None) = 已溢出（最终标为未知），Some(Some) = 有效和。
        fn add(slot: &mut Option<Option<u64>>, value: Option<u64>) {
            let Some(value) = value else {
                return;
            };
            *slot = match *slot {
                None => Some(Some(value)),
                Some(None) => Some(None),
                Some(Some(current)) => Some(current.checked_add(value)),
            };
        }
        let mut input = None;
        let mut output = None;
        let mut total = None;
        let mut cache_read = None;
        let mut cache_write = None;
        let mut cache_write_1h = None;
        let mut reasoning = None;
        let mut cost_all_known = !requests.is_empty();
        let mut cost_microusd = None;
        for request in requests {
            let Some(usage) = request.usage.as_ref() else {
                cost_all_known = false;
                continue;
            };
            add(&mut input, usage.input_tokens);
            add(&mut output, usage.output_tokens);
            add(&mut total, usage.total_tokens);
            add(&mut cache_read, usage.cache_read_tokens);
            add(&mut cache_write, usage.cache_write_tokens);
            add(&mut cache_write_1h, usage.cache_write_1h_tokens);
            add(&mut reasoning, usage.reasoning_tokens);
            match usage.cost_summary.as_ref() {
                Some(cost) if cost.currency == "USD" => {
                    cost_microusd = match cost_microusd {
                        None => Some(Some(cost.amount_microusd)),
                        Some(None) => Some(None),
                        Some(Some(current)) => Some(current.checked_add(cost.amount_microusd)),
                    };
                }
                _ => cost_all_known = false,
            }
        }
        Self {
            input_tokens: input.flatten(),
            output_tokens: output.flatten(),
            total_tokens: total.flatten(),
            cache_read_tokens: cache_read.flatten(),
            cache_write_tokens: cache_write.flatten(),
            cache_write_1h_tokens: cache_write_1h.flatten(),
            reasoning_tokens: reasoning.flatten(),
            cost_microusd: (cost_all_known && cost_microusd.is_some())
                .then(|| cost_microusd.flatten())
                .flatten(),
        }
    }
}

/// 底栏与状态展示用的常量体积摘要；record 时增量维护，不随请求数增长。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageStatus {
    pub request_count: usize,
    pub unknown_requests: usize,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub cache_write_1h_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    /// 最近一次带耗时的已上报请求的整次请求平均输出速率。
    pub latest_output_tokens_per_second: Option<f64>,
    /// 最近一次请求的输入/输出、缓存命中与耗时；仅描述最近一次，缺失为 None。
    pub latest_input_tokens: Option<u64>,
    pub latest_output_tokens: Option<u64>,
    pub latest_cache_read_ratio: Option<f64>,
    pub latest_request_duration_ms: Option<u64>,
    /// 最近一次请求的可靠 USD 费用（微美元）；未知或非 USD 保持 None。
    pub latest_usd_cost_microusd: Option<u64>,
    /// 最近一次请求可用的上下文窗口与输入占比；缺失保持 None。
    pub latest_context_window: Option<u32>,
    pub latest_input_window_ratio: Option<f64>,
}

#[derive(Default)]
struct UsageStoreInner {
    snapshot: UsageSnapshot,
    status: UsageStatus,
    input_acc: Option<Option<u64>>,
    output_acc: Option<Option<u64>>,
    total_acc: Option<Option<u64>>,
    cache_read_acc: Option<Option<u64>>,
    cache_write_acc: Option<Option<u64>>,
    cache_write_1h_acc: Option<Option<u64>>,
    reasoning_acc: Option<Option<u64>>,
}

impl UsageStoreInner {
    fn record(&mut self, request: UsageRequest) {
        fn add(slot: &mut Option<Option<u64>>, value: Option<u64>) {
            let Some(value) = value else {
                return;
            };
            *slot = match *slot {
                None => Some(Some(value)),
                Some(None) => Some(None),
                Some(Some(current)) => Some(current.checked_add(value)),
            };
        }
        self.status.request_count += 1;
        if let Some(usage) = request.usage.as_ref() {
            add(&mut self.input_acc, usage.input_tokens);
            add(&mut self.output_acc, usage.output_tokens);
            add(&mut self.total_acc, usage.total_tokens);
            add(&mut self.cache_read_acc, usage.cache_read_tokens);
            add(&mut self.cache_write_acc, usage.cache_write_tokens);
            add(&mut self.cache_write_1h_acc, usage.cache_write_1h_tokens);
            add(&mut self.reasoning_acc, usage.reasoning_tokens);
            // “最近一次”口径：每次都整体覆盖，避免上一条请求的速率/占比残留。
            self.status.latest_output_tokens_per_second =
                usage.request_average_output_tokens_per_second;
            self.status.latest_input_tokens = usage.input_tokens;
            self.status.latest_output_tokens = usage.output_tokens;
            self.status.latest_cache_read_ratio = usage.cache_read_ratio;
            self.status.latest_request_duration_ms = usage.request_duration_ms;
            self.status.latest_usd_cost_microusd = usage
                .cost_summary
                .as_ref()
                .filter(|cost| cost.currency == "USD")
                .map(|cost| cost.amount_microusd);
            self.status.latest_context_window = usage.context_window;
            self.status.latest_input_window_ratio = usage.input_window_ratio;
        } else {
            self.status.unknown_requests += 1;
            self.snapshot.unknown_requests += 1;
            self.status.latest_output_tokens_per_second = None;
            self.status.latest_input_tokens = None;
            self.status.latest_output_tokens = None;
            self.status.latest_cache_read_ratio = None;
            self.status.latest_request_duration_ms = None;
            self.status.latest_usd_cost_microusd = None;
            self.status.latest_context_window = None;
            self.status.latest_input_window_ratio = None;
        }
        self.status.input_tokens = self.input_acc.flatten();
        self.status.output_tokens = self.output_acc.flatten();
        self.status.total_tokens = self.total_acc.flatten();
        self.status.cache_read_tokens = self.cache_read_acc.flatten();
        self.status.cache_write_tokens = self.cache_write_acc.flatten();
        self.status.cache_write_1h_tokens = self.cache_write_1h_acc.flatten();
        self.status.reasoning_tokens = self.reasoning_acc.flatten();
        self.snapshot.requests.push(request);
    }
}

/// 进程内用量存储：事件订阅者写入，TUI 读取；进程结束即消失。
#[derive(Default)]
pub struct UsageStore {
    inner: Mutex<UsageStoreInner>,
}

impl UsageStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> UsageSnapshot {
        self.inner
            .lock()
            .map(|guard| guard.snapshot.clone())
            .unwrap_or_default()
    }

    /// 常量体积摘要，供 TUI 底栏逐帧读取，避免每帧克隆完整请求列表。
    pub fn status(&self) -> UsageStatus {
        self.inner
            .lock()
            .map(|guard| guard.status.clone())
            .unwrap_or_default()
    }

    fn record(&self, request: UsageRequest) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.record(request);
        }
    }

    /// 供非总线路径直接记入同一条用量账；事件路径会补上 provider/model。
    pub fn record_provider_completed(&self, summary: Option<UsageSummary>) {
        self.record(UsageRequest {
            provider_id: None,
            protocol: None,
            model: None,
            usage: summary,
        });
    }
}

impl EventSubscriber for UsageStore {
    fn on_event(&self, event: &LifecycleEvent) {
        if let Some(EventPayload::ProviderTurn {
            provider,
            protocol,
            model,
            usage_summary,
            ..
        }) = &event.detail
        {
            self.record(UsageRequest {
                provider_id: Some(provider.clone()),
                protocol: protocol.clone(),
                model: Some(model.clone()),
                usage: usage_summary.as_deref().cloned(),
            });
        }
    }
}

impl std::fmt::Debug for UsageStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("UsageStore")
            .field("snapshot", &self.snapshot())
            .finish()
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    use super::*;

    fn metadata() -> ModelMetadata {
        ModelMetadata {
            context_window: Some(200_000),
            context_window_scope: Some(ContextWindowScope::InputOnly),
            context_window_source: Some("https://example.test/models"),
            context_window_verified_at: Some("2026-12-29"),
            ..ModelMetadata::default()
        }
    }

    fn usage(input: u64, output: u64) -> TokenUsage {
        TokenUsage {
            input_tokens: input,
            output_tokens: output,
            ..TokenUsage::default()
        }
    }

    #[test]
    fn summary_uses_total_input_including_cache_as_denominator() {
        let mut value = usage(100, 40);
        value.cache_read_tokens = Some(0);
        value.cache_creation_tokens = Some(20);
        value.cache_write_1h_tokens = Some(10);
        value.reasoning_tokens = Some(15);
        let summary = UsageSummary::from_token_usage(&value, &metadata(), 2_000).unwrap();
        assert_eq!(summary.total_tokens, Some(140));
        assert_eq!(summary.cache_read_ratio, Some(0.0));
        assert_eq!(summary.input_window_ratio, Some(0.0005));
        assert_eq!(summary.request_average_output_tokens_per_second, Some(20.0));
        assert_eq!(summary.cache_write_1h_tokens, Some(10));
        assert_eq!(summary.reasoning_tokens, Some(15));
    }

    #[test]
    fn missing_cache_is_unknown_not_zero_and_zero_input_ratio_is_unknown() {
        let summary = UsageSummary::from_token_usage(&usage(0, 5), &metadata(), 0).unwrap();
        assert_eq!(summary.cache_read_ratio, None);
        assert_eq!(summary.input_window_ratio, Some(0.0));
        assert_eq!(summary.request_duration_ms, Some(0));
        assert_eq!(summary.request_average_output_tokens_per_second, None);
        let missing = UsageSummary::from_token_usage(&usage(10, 5), &metadata(), 100).unwrap();
        assert_eq!(missing.cache_read_ratio, None);
        assert_eq!(missing.cache_write_tokens, None);
    }

    #[test]
    fn non_input_only_scopes_do_not_produce_window_ratio() {
        for scope in [
            ContextWindowScope::InputOutputTotal,
            ContextWindowScope::Unspecified,
        ] {
            let meta = ModelMetadata {
                context_window_scope: Some(scope),
                ..metadata()
            };
            let summary = UsageSummary::from_token_usage(&usage(10, 5), &meta, 100).unwrap();
            assert_eq!(summary.context_window, Some(200_000));
            assert_eq!(summary.context_window_scope, Some(scope));
            assert_eq!(summary.input_window_ratio, None);
        }
    }

    #[test]
    fn input_only_ratio_can_exceed_one() {
        let meta = ModelMetadata {
            context_window: Some(10),
            ..metadata()
        };
        let summary = UsageSummary::from_token_usage(&usage(25, 1), &meta, 1).unwrap();
        assert_eq!(summary.input_window_ratio, Some(2.5));
    }

    #[test]
    fn token_validation_rejects_bad_subsets_and_overflow() {
        let mut value = usage(100, 10);
        value.cache_read_tokens = Some(80);
        value.cache_creation_tokens = Some(30);
        assert!(value.validate().is_err());

        let mut value = usage(100, 10);
        value.cache_creation_tokens = Some(20);
        value.cache_write_1h_tokens = Some(21);
        assert!(value.validate().is_err());

        let mut value = usage(100, 10);
        value.reasoning_tokens = Some(11);
        assert!(value.validate().is_err());

        let value = usage(u64::MAX, 1);
        assert!(UsageSummary::from_token_usage(&value, &metadata(), 1).is_none());
    }

    #[test]
    fn store_counts_known_and_unknown_without_zero_filling() {
        let store = UsageStore::new();
        assert_eq!(store.snapshot(), UsageSnapshot::default());
        store.record_provider_completed(None);
        let mut first = UsageSummary::from_token_usage(&usage(10, 5), &metadata(), 100).unwrap();
        first.cache_read_tokens = Some(7);
        store.record_provider_completed(Some(first.clone()));
        store.record_provider_completed(Some(first));
        let snapshot = store.snapshot();
        assert_eq!(snapshot.unknown_requests, 1);
        assert_eq!(snapshot.requests.len(), 3);
        assert!(snapshot.requests[0].usage.is_none());
        let totals = UsageTotals::from_requests(&snapshot.requests);
        assert_eq!(totals.input_tokens, Some(20));
        assert_eq!(totals.output_tokens, Some(10));
        assert_eq!(totals.cache_read_tokens, Some(14));
        assert_eq!(totals.cache_write_tokens, None);
        assert_eq!(totals.reasoning_tokens, None);
    }

    #[test]
    fn cumulative_overflow_becomes_unknown_not_saturated() {
        let first = UsageSummary {
            input_tokens: Some(u64::MAX),
            output_tokens: Some(0),
            cache_read_tokens: Some(0),
            total_tokens: Some(u64::MAX),
            ..UsageSummary::default()
        };
        let second = UsageSummary {
            input_tokens: Some(1),
            output_tokens: Some(0),
            total_tokens: Some(1),
            ..UsageSummary::default()
        };
        let requests = vec![
            UsageRequest {
                provider_id: None,
                protocol: None,
                model: None,
                usage: Some(first),
            },
            UsageRequest {
                provider_id: None,
                protocol: None,
                model: None,
                usage: Some(second),
            },
        ];
        let totals = UsageTotals::from_requests(&requests);
        assert_eq!(totals.input_tokens, None);
        assert_eq!(totals.output_tokens, Some(0));
        assert_eq!(totals.cache_read_tokens, Some(0));
    }

    fn cost_estimate(amount_microusd: u64) -> CostSummary {
        CostSummary {
            amount_microusd,
            currency: "USD".to_owned(),
            kind: CostKind::LocalEstimate,
            source: "https://example.test/pricing".to_owned(),
            verified_at: Some("2026-12-29".to_owned()),
            conditions: vec!["service_tier:standard".to_owned()],
        }
    }

    #[test]
    fn cost_totals_are_exact_and_require_complete_usd_values() {
        let with_cost = |input: u64, cost: Option<CostSummary>| UsageRequest {
            provider_id: None,
            protocol: None,
            model: None,
            usage: Some(
                UsageSummary::from_token_usage(&usage(input, 0), &metadata(), 1)
                    .unwrap()
                    .with_cost(cost),
            ),
        };
        let zero = UsageSummary::from_token_usage(&usage(0, 0), &metadata(), 1)
            .unwrap()
            .with_cost(Some(CostSummary {
                amount_microusd: 0,
                ..cost_estimate(0)
            }));
        let requests = vec![
            with_cost(1, Some(cost_estimate(1))),
            with_cost(
                2,
                Some(CostSummary {
                    amount_microusd: 999_999,
                    ..cost_estimate(999_999)
                }),
            ),
            UsageRequest {
                provider_id: None,
                protocol: None,
                model: None,
                usage: Some(zero),
            },
        ];
        let totals = UsageTotals::from_requests(&requests);
        assert_eq!(totals.cost_microusd, Some(1_000_000));

        let mut unknown_cost = requests.clone();
        unknown_cost[1].usage.as_mut().unwrap().cost_summary = None;
        assert_eq!(
            UsageTotals::from_requests(&unknown_cost).cost_microusd,
            None
        );

        let mut other_currency = requests.clone();
        other_currency[0].usage.as_mut().unwrap().cost_summary = Some(CostSummary {
            currency: "EUR".to_owned(),
            ..cost_estimate(1)
        });
        assert_eq!(
            UsageTotals::from_requests(&other_currency).cost_microusd,
            None
        );

        let mut missing_usage = requests.clone();
        missing_usage[0].usage = None;
        assert_eq!(
            UsageTotals::from_requests(&missing_usage).cost_microusd,
            None
        );

        let mut overflow = requests.clone();
        overflow[0].usage.as_mut().unwrap().cost_summary = Some(cost_estimate(u64::MAX));
        assert_eq!(UsageTotals::from_requests(&overflow).cost_microusd, None);
    }

    #[test]
    fn cost_summary_formats_fixed_six_decimals() {
        assert_eq!(cost_estimate(0).format_usd(), "$0.000000");
        assert_eq!(cost_estimate(1).format_usd(), "$0.000001");
        assert_eq!(cost_estimate(1_234_567).format_usd(), "$1.234567");
    }

    #[test]
    fn store_keeps_unknown_request_order_and_provider_model() {
        let store = UsageStore::new();
        let event = LifecycleEvent::provider_completed("provider.openai", "gpt-5", 10, None);
        store.on_event(&event);
        let summary = UsageSummary::from_token_usage(&usage(5, 1), &metadata(), 10);
        store.on_event(&LifecycleEvent::provider_completed_with_protocol(
            "anthropic",
            Some("anthropic"),
            "claude",
            10,
            summary,
        ));
        let snapshot = store.snapshot();
        assert_eq!(snapshot.unknown_requests, 1);
        assert_eq!(snapshot.requests.len(), 2);
        assert!(snapshot.requests[0].usage.is_none());
        assert_eq!(
            snapshot.requests[0].provider_id.as_deref(),
            Some("provider.openai")
        );
        assert!(snapshot.requests[0].protocol.is_none());
        assert_eq!(
            snapshot.requests[1].provider_id.as_deref(),
            Some("anthropic")
        );
        assert_eq!(snapshot.requests[1].protocol.as_deref(), Some("anthropic"));
        assert_eq!(snapshot.requests[1].model.as_deref(), Some("claude"));
        assert!(!store.snapshot().requests[0].usage.is_some());
    }

    #[test]
    fn status_tracks_latest_request_fields_and_clears_on_unknown() {
        let store = UsageStore::new();
        let mut first =
            UsageSummary::from_token_usage(&usage(100, 40), &metadata(), 2_000).unwrap();
        first.cache_read_tokens = Some(80);
        first.cache_read_ratio = Some(0.8);
        first.cost_summary = Some(cost_estimate(123));
        store.record_provider_completed(Some(first));
        let status = store.status();
        assert_eq!(status.latest_input_tokens, Some(100));
        assert_eq!(status.latest_output_tokens, Some(40));
        assert_eq!(status.latest_cache_read_ratio, Some(0.8));
        assert_eq!(status.latest_request_duration_ms, Some(2_000));
        assert_eq!(status.latest_usd_cost_microusd, Some(123));
        assert_eq!(status.latest_output_tokens_per_second, Some(20.0));
        assert_eq!(status.latest_context_window, Some(200_000));
        assert_eq!(status.latest_input_window_ratio, Some(0.0005));

        store.record_provider_completed(None);
        let status = store.status();
        assert_eq!(status.latest_input_tokens, None);
        assert_eq!(status.latest_output_tokens, None);
        assert_eq!(status.latest_cache_read_ratio, None);
        assert_eq!(status.latest_request_duration_ms, None);
        assert_eq!(status.latest_usd_cost_microusd, None);
        assert_eq!(status.latest_output_tokens_per_second, None);
        assert_eq!(status.latest_context_window, None);
        assert_eq!(status.latest_input_window_ratio, None);
        // 会话累计仍保留；只有“最近一次”被清空。
        assert_eq!(status.input_tokens, Some(100));
        assert_eq!(status.output_tokens, Some(40));
    }
}
