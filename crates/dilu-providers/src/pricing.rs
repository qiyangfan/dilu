//! 结构化模型价格规则与本地费用估算。
//!
//! 只消费 provider 回报的计费单元与可观察的请求条件；任一会改变价格的
//! 条件、token 拆分或条目有效期无法确认时返回 None（未知），绝不套默认档位。

use dilu_core::ProviderId;
use dilu_core::usage::{
    BillingConditions, CacheMode, CostKind, CostSummary, ServiceTier, UsageRecord,
};

const VERIFIED_AT: &str = "2026-12-29";
const VALID_DAYS: u32 = 30;
const ANTHROPIC_SOURCE: &str = "https://platform.claude.com/docs/en/about-claude/pricing";
const OPENAI_SOURCE: &str = "https://developers.openai.com/api/docs/pricing";
const GEMINI_SOURCE: &str = "https://ai.google.dev/gemini-api/docs/pricing";
const DEEPSEEK_SOURCE: &str = "https://api-docs.deepseek.com/quick_start/pricing";

/// 一个精确 `(provider, model)` 条目的价格元数据与适用规则。
#[derive(Debug)]
pub struct PricingEntry {
    pub provider: ProviderId,
    pub model: &'static str,
    pub currency: &'static str,
    pub source: &'static str,
    pub verified_at: &'static str,
    pub valid_days: u32,
    pub rules: &'static [PriceRule],
}

/// 一条带适用条件的计费规则；`cache_mode=None` 表示不限缓存模式。
#[derive(Debug)]
pub struct PriceRule {
    pub service_tier: ServiceTier,
    pub cache_mode: Option<CacheMode>,
    pub required_region: Option<&'static str>,
    pub cache_ttl_seconds: Option<u64>,
    pub time_window: Option<TimeWindow>,
    pub tiers: &'static [PriceTier],
}

/// 按 provider 回报的总输入 token 选档；`above_input_tokens` 为严格下界，
/// `0` 表示基础档（输入为 0 时也适用）。
#[derive(Debug)]
pub struct PriceTier {
    pub label: &'static str,
    pub above_input_tokens: u64,
    pub input_microusd_per_million: u64,
    pub output_microusd_per_million: u64,
    pub cache_read_microusd_per_million: u64,
    /// 5 分钟/默认缓存写单价；None 表示按普通输入同价。
    pub cache_write_microusd_per_million: Option<u64>,
    /// 1 小时缓存写单价；Some 时要求 usage 给出 `cache_write_1h_tokens` 拆分。
    pub cache_write_1h_microusd_per_million: Option<u64>,
    /// 显式缓存按存储时长计费；Some 时要求缓存模式为显式且时长已知。
    pub explicit_cache_storage_microusd_per_million_token_hour: Option<u64>,
}

/// 按请求开始时间（UTC）生效的价格时段；结束分钟为开区间。
#[derive(Debug)]
pub struct TimeWindow {
    pub label: &'static str,
    pub start_minute_utc: u16,
    pub end_minute_utc: u16,
    pub weekdays_only: bool,
    /// 为 true 时，北京时间当天的中国法定节假日不进入该窗口；日历未覆盖的
    /// 年份在窗口内返回未知，不能猜成高峰或优惠时段。
    pub exclude_china_public_holidays: bool,
    /// 基准价的百分比，例如 50 表示半价、100 表示原价。
    pub multiplier_x100: u32,
}

macro_rules! anthropic_tier {
    ($input:expr, $output:expr, $read:expr, $write:expr, $write_1h:expr) => {
        &[PriceTier {
            label: "standard",
            above_input_tokens: 0,
            input_microusd_per_million: $input,
            output_microusd_per_million: $output,
            cache_read_microusd_per_million: $read,
            cache_write_microusd_per_million: Some($write),
            cache_write_1h_microusd_per_million: Some($write_1h),
            explicit_cache_storage_microusd_per_million_token_hour: None,
        }]
    };
}

// 固定静态档位常量：编译期切片引用上面宏无法在 const 中共享，故用静态数组。
static ANTHROPIC_SONNET_TIERS: &[PriceTier] =
    anthropic_tier!(3_000_000, 15_000_000, 300_000, 3_750_000, 6_000_000);
static ANTHROPIC_OPUS_TIERS: &[PriceTier] =
    anthropic_tier!(15_000_000, 75_000_000, 1_500_000, 18_750_000, 30_000_000);
static ANTHROPIC_HAIKU_TIERS: &[PriceTier] =
    anthropic_tier!(1_000_000, 5_000_000, 100_000, 1_250_000, 2_000_000);

static OPENAI_GPT5_TIERS: &[PriceTier] = &[
    PriceTier {
        label: "standard (<=272k input)",
        above_input_tokens: 0,
        input_microusd_per_million: 1_250_000,
        output_microusd_per_million: 10_000_000,
        cache_read_microusd_per_million: 125_000,
        cache_write_microusd_per_million: None,
        cache_write_1h_microusd_per_million: None,
        explicit_cache_storage_microusd_per_million_token_hour: None,
    },
    PriceTier {
        label: "long_context (>272k input)",
        above_input_tokens: 272_000,
        input_microusd_per_million: 2_500_000,
        output_microusd_per_million: 15_000_000,
        cache_read_microusd_per_million: 250_000,
        cache_write_microusd_per_million: None,
        cache_write_1h_microusd_per_million: None,
        explicit_cache_storage_microusd_per_million_token_hour: None,
    },
];

macro_rules! simple_tiers {
    ($input:expr, $output:expr, $read:expr) => {
        &[PriceTier {
            label: "standard",
            above_input_tokens: 0,
            input_microusd_per_million: $input,
            output_microusd_per_million: $output,
            cache_read_microusd_per_million: $read,
            cache_write_microusd_per_million: None,
            cache_write_1h_microusd_per_million: None,
            explicit_cache_storage_microusd_per_million_token_hour: None,
        }]
    };
}

static OPENAI_GPT5_MINI_TIERS: &[PriceTier] = simple_tiers!(250_000, 2_000_000, 25_000);
static OPENAI_GPT41_TIERS: &[PriceTier] = simple_tiers!(2_000_000, 8_000_000, 500_000);
static OPENAI_GPT4O_TIERS: &[PriceTier] = simple_tiers!(2_500_000, 10_000_000, 1_250_000);
// DeepSeek 标准档为高峰价；优惠时段规则在下面按 50% 折扣应用。
static DEEPSEEK_FLASH_TIERS: &[PriceTier] = simple_tiers!(300_000, 1_200_000, 6_000);
static DEEPSEEK_V4_PRO_TIERS: &[PriceTier] = simple_tiers!(1_320_000, 3_960_000, 44_000);

// Gemini 3.1 Pro Preview：<=200k / >200k 输入分档，缓存存储按小时计费。
static GEMINI_PRO_TIERS: &[PriceTier] = &[
    PriceTier {
        label: "standard (<=200k input)",
        above_input_tokens: 0,
        input_microusd_per_million: 2_000_000,
        output_microusd_per_million: 12_000_000,
        cache_read_microusd_per_million: 200_000,
        cache_write_microusd_per_million: None,
        cache_write_1h_microusd_per_million: None,
        explicit_cache_storage_microusd_per_million_token_hour: Some(4_500_000),
    },
    PriceTier {
        label: "long_context (>200k input)",
        above_input_tokens: 200_000,
        input_microusd_per_million: 4_000_000,
        output_microusd_per_million: 18_000_000,
        cache_read_microusd_per_million: 400_000,
        cache_write_microusd_per_million: None,
        cache_write_1h_microusd_per_million: None,
        explicit_cache_storage_microusd_per_million_token_hour: Some(4_500_000),
    },
];

static GEMINI_FLASH_LITE_TIERS: &[PriceTier] = &[PriceTier {
    label: "standard",
    above_input_tokens: 0,
    input_microusd_per_million: 300_000,
    output_microusd_per_million: 2_500_000,
    cache_read_microusd_per_million: 30_000,
    cache_write_microusd_per_million: None,
    cache_write_1h_microusd_per_million: None,
    explicit_cache_storage_microusd_per_million_token_hour: Some(1_000_000),
}];

// 规则通过静态数组共享同一组档位，避免重复定义。
macro_rules! implicit_rule {
    ($tiers:expr) => {
        &[PriceRule {
            service_tier: ServiceTier::Standard,
            cache_mode: Some(CacheMode::Implicit),
            required_region: None,
            cache_ttl_seconds: None,
            time_window: None,
            tiers: $tiers,
        }]
    };
}

// 国务院办公厅公布的年度放假日期范围（含周末，周末本身已按优惠时段计费）。
// 2025：国办发明电〔2024〕12号；2026：国办发明电〔2025〕7号；2027：国办发明电〔2026〕10号。
struct ChinaHolidayCalendar {
    year: i64,
    ranges: &'static [(u8, u8, u8, u8)],
}

static CHINA_PUBLIC_HOLIDAYS: &[ChinaHolidayCalendar] = &[
    ChinaHolidayCalendar {
        year: 2025,
        ranges: &[
            (1, 1, 1, 1),
            (1, 28, 2, 4),
            (4, 4, 4, 6),
            (5, 1, 5, 5),
            (5, 31, 6, 2),
            (10, 1, 10, 8),
        ],
    },
    ChinaHolidayCalendar {
        year: 2026,
        ranges: &[
            (1, 1, 1, 3),
            (2, 15, 2, 23),
            (4, 4, 4, 6),
            (5, 1, 5, 5),
            (6, 19, 6, 21),
            (9, 25, 9, 27),
            (10, 1, 10, 7),
        ],
    },
    ChinaHolidayCalendar {
        year: 2027,
        ranges: &[
            (1, 1, 1, 3),
            (2, 5, 2, 13),
            (4, 3, 4, 5),
            (5, 1, 5, 5),
            (6, 9, 6, 9),
            (9, 15, 9, 15),
            (10, 1, 10, 7),
        ],
    },
];

static ANTHROPIC_SONNET_RULES: &[PriceRule] = implicit_rule!(ANTHROPIC_SONNET_TIERS);
static ANTHROPIC_OPUS_RULES: &[PriceRule] = implicit_rule!(ANTHROPIC_OPUS_TIERS);
static ANTHROPIC_HAIKU_RULES: &[PriceRule] = implicit_rule!(ANTHROPIC_HAIKU_TIERS);
static OPENAI_GPT5_RULES: &[PriceRule] = implicit_rule!(OPENAI_GPT5_TIERS);
static OPENAI_GPT5_MINI_RULES: &[PriceRule] = implicit_rule!(OPENAI_GPT5_MINI_TIERS);
static OPENAI_GPT41_RULES: &[PriceRule] = implicit_rule!(OPENAI_GPT41_TIERS);
static OPENAI_GPT4O_RULES: &[PriceRule] = implicit_rule!(OPENAI_GPT4O_TIERS);

macro_rules! deepseek_rules {
    ($tiers:expr) => {
        &[
            PriceRule {
                service_tier: ServiceTier::Standard,
                cache_mode: Some(CacheMode::Implicit),
                required_region: None,
                cache_ttl_seconds: None,
                time_window: Some(TimeWindow {
                    label: "peak_weekday_utc_0100_0400",
                    start_minute_utc: 60,
                    end_minute_utc: 240,
                    weekdays_only: true,
                    exclude_china_public_holidays: true,
                    multiplier_x100: 100,
                }),
                tiers: $tiers,
            },
            PriceRule {
                service_tier: ServiceTier::Standard,
                cache_mode: Some(CacheMode::Implicit),
                required_region: None,
                cache_ttl_seconds: None,
                time_window: Some(TimeWindow {
                    label: "peak_weekday_utc_0600_1000",
                    start_minute_utc: 360,
                    end_minute_utc: 600,
                    weekdays_only: true,
                    exclude_china_public_holidays: true,
                    multiplier_x100: 100,
                }),
                tiers: $tiers,
            },
            // start == end 的全天窗口兜底匹配所有非高峰时段（含周末与节假日）。
            PriceRule {
                service_tier: ServiceTier::Standard,
                cache_mode: Some(CacheMode::Implicit),
                required_region: None,
                cache_ttl_seconds: None,
                time_window: Some(TimeWindow {
                    label: "off_peak_weekday_weekend_holiday",
                    start_minute_utc: 0,
                    end_minute_utc: 0,
                    weekdays_only: false,
                    exclude_china_public_holidays: false,
                    multiplier_x100: 50,
                }),
                tiers: $tiers,
            },
        ]
    };
}

static DEEPSEEK_FLASH_RULES: &[PriceRule] = deepseek_rules!(DEEPSEEK_FLASH_TIERS);
static DEEPSEEK_V4_PRO_RULES: &[PriceRule] = deepseek_rules!(DEEPSEEK_V4_PRO_TIERS);

static GEMINI_IMPLICIT_RULES: &[PriceRule] = &[
    PriceRule {
        service_tier: ServiceTier::Standard,
        cache_mode: Some(CacheMode::Implicit),
        required_region: None,
        cache_ttl_seconds: None,
        time_window: None,
        tiers: GEMINI_PRO_TIERS,
    },
    PriceRule {
        service_tier: ServiceTier::Standard,
        cache_mode: Some(CacheMode::Explicit),
        required_region: None,
        cache_ttl_seconds: None,
        time_window: None,
        tiers: GEMINI_PRO_TIERS,
    },
];

static GEMINI_FLASH_LITE_RULES: &[PriceRule] = &[
    PriceRule {
        service_tier: ServiceTier::Standard,
        cache_mode: Some(CacheMode::Implicit),
        required_region: None,
        cache_ttl_seconds: None,
        time_window: None,
        tiers: GEMINI_FLASH_LITE_TIERS,
    },
    PriceRule {
        service_tier: ServiceTier::Standard,
        cache_mode: Some(CacheMode::Explicit),
        required_region: None,
        cache_ttl_seconds: None,
        time_window: None,
        tiers: GEMINI_FLASH_LITE_TIERS,
    },
];

macro_rules! entry {
    ($provider:expr, $model:expr, $source:expr, $rules:expr) => {
        PricingEntry {
            provider: $provider,
            model: $model,
            currency: "USD",
            source: $source,
            verified_at: VERIFIED_AT,
            valid_days: VALID_DAYS,
            rules: $rules,
        }
    };
}

static PRICING: &[PricingEntry] = &[
    entry!(
        ProviderId::Anthropic,
        "claude-sonnet-4-5-20250929",
        ANTHROPIC_SOURCE,
        ANTHROPIC_SONNET_RULES
    ),
    entry!(
        ProviderId::Anthropic,
        "claude-opus-4-1-20250805",
        ANTHROPIC_SOURCE,
        ANTHROPIC_OPUS_RULES
    ),
    entry!(
        ProviderId::Anthropic,
        "claude-haiku-4-5-20251001",
        ANTHROPIC_SOURCE,
        ANTHROPIC_HAIKU_RULES
    ),
    entry!(
        ProviderId::OpenAiChat,
        "gpt-5",
        OPENAI_SOURCE,
        OPENAI_GPT5_RULES
    ),
    entry!(
        ProviderId::OpenAiResponses,
        "gpt-5",
        OPENAI_SOURCE,
        OPENAI_GPT5_RULES
    ),
    entry!(
        ProviderId::OpenAiChat,
        "gpt-5-mini",
        OPENAI_SOURCE,
        OPENAI_GPT5_MINI_RULES
    ),
    entry!(
        ProviderId::OpenAiResponses,
        "gpt-5-mini",
        OPENAI_SOURCE,
        OPENAI_GPT5_MINI_RULES
    ),
    entry!(
        ProviderId::OpenAiChat,
        "gpt-4.1",
        OPENAI_SOURCE,
        OPENAI_GPT41_RULES
    ),
    entry!(
        ProviderId::OpenAiResponses,
        "gpt-4.1",
        OPENAI_SOURCE,
        OPENAI_GPT41_RULES
    ),
    entry!(
        ProviderId::OpenAiChat,
        "gpt-4o",
        OPENAI_SOURCE,
        OPENAI_GPT4O_RULES
    ),
    entry!(
        ProviderId::OpenAiResponses,
        "gpt-4o",
        OPENAI_SOURCE,
        OPENAI_GPT4O_RULES
    ),
    entry!(
        ProviderId::Gemini,
        "gemini-3.1-pro-preview",
        GEMINI_SOURCE,
        GEMINI_IMPLICIT_RULES
    ),
    entry!(
        ProviderId::Gemini,
        "gemini-3.5-flash-lite",
        GEMINI_SOURCE,
        GEMINI_FLASH_LITE_RULES
    ),
    entry!(
        ProviderId::DeepSeek,
        "deepseek-flash",
        DEEPSEEK_SOURCE,
        DEEPSEEK_FLASH_RULES
    ),
    entry!(
        ProviderId::DeepSeek,
        "deepseek-v4-pro",
        DEEPSEEK_SOURCE,
        DEEPSEEK_V4_PRO_RULES
    ),
];

fn provider_label(provider: ProviderId) -> &'static str {
    match provider {
        ProviderId::Anthropic => "anthropic",
        ProviderId::OpenAiChat => "openai_chat",
        ProviderId::OpenAiResponses => "openai_responses",
        ProviderId::Gemini => "gemini",
        ProviderId::OpenAiCompatible => "openai_compatible",
        ProviderId::DeepSeek => "deepseek",
    }
}

/// 按精确 `(provider, model)` 查询价格元数据；alias 与 custom endpoint 返回 None。
pub fn lookup(provider: ProviderId, model: &str) -> Option<&'static PricingEntry> {
    PRICING
        .iter()
        .find(|entry| entry.provider == provider && entry.model == model)
}

/// 计算单次请求费用；provider 实际费用优先，否则本地估算，无法确认则 None。
pub fn estimate_cost(
    provider: ProviderId,
    model: &str,
    usage: Option<&UsageRecord>,
    conditions: &BillingConditions,
) -> Option<CostSummary> {
    let usage = usage?;
    if let Some(amount_microusd) = usage.reported_cost_microusd {
        return Some(CostSummary {
            amount_microusd,
            currency: "USD".to_owned(),
            kind: CostKind::ProviderReported,
            source: format!("{} response usage cost", provider_label(provider)),
            verified_at: None,
            conditions: Vec::new(),
        });
    }
    let entry = lookup(provider, model)?;
    if entry.currency != "USD" {
        return None;
    }
    let evaluation = conditions.evaluation_unix_seconds?;
    if !entry_is_fresh(entry.verified_at, entry.valid_days, evaluation) {
        return None;
    }
    validate_token_subsets(usage)?;
    let input = usage.input_tokens?;
    let output = usage.output_tokens?;
    let service_tier = conditions.service_tier?;
    let cache_mode = conditions.cache_mode?;
    let has_time_windows = entry.rules.iter().any(|rule| rule.time_window.is_some());
    let request_start = conditions.request_start_unix_seconds;
    if has_time_windows && request_start.is_none() {
        return None;
    }
    let mut matched_rule: Option<(&PriceRule, Option<&TimeWindow>)> = None;
    for rule in entry.rules {
        let base_matches = rule.service_tier == service_tier
            && rule
                .cache_mode
                .is_none_or(|required| required == cache_mode)
            && rule
                .required_region
                .is_none_or(|required| conditions.region.as_deref() == Some(required))
            && rule
                .cache_ttl_seconds
                .is_none_or(|required| conditions.cache_ttl_seconds == Some(required));
        if !base_matches {
            continue;
        }
        match rule.time_window.as_ref() {
            Some(window) => {
                if let Some(start) = request_start {
                    let (inside, weekday_ok) = time_window_state(window, start);
                    if inside && weekday_ok {
                        if window.exclude_china_public_holidays {
                            match is_china_public_holiday(start) {
                                Some(true) => continue,
                                Some(false) => {}
                                None => return None,
                            }
                        }
                        matched_rule = Some((rule, Some(window)));
                        break;
                    }
                }
            }
            None => {
                if matched_rule.is_none() {
                    matched_rule = Some((rule, None));
                }
            }
        }
    }
    let (rule, active_window) = matched_rule?;
    let tier = rule
        .tiers
        .iter()
        .filter(|tier| tier.above_input_tokens == 0 || input > tier.above_input_tokens)
        .max_by_key(|tier| tier.above_input_tokens)?;
    let mut conditions_summary = vec![
        format!("service_tier:{}", service_tier.as_str()),
        format!("cache_mode:{}", cache_mode.as_str()),
        format!("input_tier:{}", tier.label),
    ];
    let mut multiplier_x100 = 100_u32;
    if has_time_windows {
        if let Some(window) = active_window {
            multiplier_x100 = window.multiplier_x100;
            conditions_summary.push(format!("time_window:{}", window.label));
        } else {
            conditions_summary.push("time_window:standard".to_owned());
        }
    }
    if rule.cache_ttl_seconds.is_some()
        && let Some(ttl) = conditions.cache_ttl_seconds
    {
        conditions_summary.push(format!("cache_ttl_seconds:{ttl}"));
    }
    let input_rate = tier.input_microusd_per_million;
    let output_rate = tier.output_microusd_per_million;
    let read_rate = tier.cache_read_microusd_per_million;
    let write_rate = tier.cache_write_microusd_per_million.unwrap_or(input_rate);
    let write_1h_rate = tier
        .cache_write_1h_microusd_per_million
        .unwrap_or(write_rate);

    let cache_read = if read_rate != input_rate {
        usage.cache_read_tokens?
    } else {
        usage.cache_read_tokens.unwrap_or(0)
    };
    let uses_explicit_storage = cache_mode == CacheMode::Explicit
        && tier
            .explicit_cache_storage_microusd_per_million_token_hour
            .is_some();
    let cache_write =
        if write_rate != input_rate || write_1h_rate != input_rate || uses_explicit_storage {
            usage.cache_write_tokens?
        } else {
            usage.cache_write_tokens.unwrap_or(0)
        };
    let cache_write_1h = if write_1h_rate != write_rate {
        let write_1h = usage.cache_write_1h_tokens?;
        if write_1h > cache_write {
            return None;
        }
        write_1h
    } else {
        0
    };
    if cache_read.checked_add(cache_write)? > input {
        return None;
    }
    let uncached_input = input - cache_read - cache_write;
    let cache_write_5m = cache_write - cache_write_1h;

    let mut numerator: u128 = 0;
    for (tokens, rate) in [
        (uncached_input, input_rate),
        (output, output_rate),
        (cache_read, read_rate),
        (cache_write_5m, write_rate),
        (cache_write_1h, write_1h_rate),
    ] {
        let term = u128::from(tokens).checked_mul(u128::from(rate))?;
        numerator = numerator.checked_add(term)?;
    }
    let token_cost = round_div(
        numerator.checked_mul(u128::from(multiplier_x100))?,
        100_000_000,
    )?;

    let mut total = u128::from(token_cost);
    if let Some(storage_rate) = tier.explicit_cache_storage_microusd_per_million_token_hour
        && cache_mode == CacheMode::Explicit
    {
        let storage_seconds = conditions.explicit_cache_storage_seconds?;
        let storage_tokens = usage.cache_write_tokens?;
        let storage_numerator = u128::from(storage_tokens)
            .checked_mul(u128::from(storage_rate))?
            .checked_mul(u128::from(storage_seconds))?;
        let storage_cost = round_div(storage_numerator, 3_600_000_000)?;
        total = total.checked_add(u128::from(storage_cost))?;
        conditions_summary.push(format!("explicit_cache_storage_seconds:{storage_seconds}"));
    }
    let amount_microusd = u64::try_from(total).ok()?;
    Some(CostSummary {
        amount_microusd,
        currency: "USD".to_owned(),
        kind: CostKind::LocalEstimate,
        source: entry.source.to_owned(),
        verified_at: Some(entry.verified_at.to_owned()),
        conditions: conditions_summary,
    })
}

fn validate_token_subsets(usage: &UsageRecord) -> Option<()> {
    if let (Some(input), Some(read), Some(write)) = (
        usage.input_tokens,
        usage.cache_read_tokens,
        usage.cache_write_tokens,
    ) {
        if read.checked_add(write)? > input {
            return None;
        }
    } else {
        if let (Some(input), Some(read)) = (usage.input_tokens, usage.cache_read_tokens)
            && read > input
        {
            return None;
        }
        if let (Some(input), Some(write)) = (usage.input_tokens, usage.cache_write_tokens)
            && write > input
        {
            return None;
        }
    }
    if let (Some(write), Some(write_1h)) = (usage.cache_write_tokens, usage.cache_write_1h_tokens)
        && write_1h > write
    {
        return None;
    }
    if usage.cache_write_1h_tokens.is_some() && usage.cache_write_tokens.is_none() {
        return None;
    }
    if let (Some(output), Some(reasoning)) = (usage.output_tokens, usage.reasoning_tokens)
        && reasoning > output
    {
        return None;
    }
    Some(())
}

fn round_div(numerator: u128, denominator: u128) -> Option<u64> {
    let quotient = numerator
        .checked_add(denominator / 2)?
        .checked_div(denominator)?;
    u64::try_from(quotient).ok()
}

fn entry_is_fresh(verified_at: &str, valid_days: u32, evaluation_unix: u64) -> bool {
    let Some(verified_day) = parse_date_days(verified_at) else {
        return false;
    };
    let evaluation_day = (evaluation_unix / 86_400) as i64;
    let elapsed = evaluation_day - verified_day;
    elapsed >= 0 && elapsed <= i64::from(valid_days)
}

fn parse_date_days(date: &str) -> Option<i64> {
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: u32 = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) || day == 0 {
        return None;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let max_day = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if day > max_day {
        return None;
    }
    let year = if month <= 2 {
        year.checked_sub(1)?
    } else {
        year
    };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let shifted_month = i64::from((month + 9) % 12);
    let day_of_year = (153 * shifted_month + 2) / 5 + i64::from(day) - 1;
    let day_of_era = yoe * 365 + yoe / 4 - yoe / 100 + day_of_year;
    Some(era * 146_097 + day_of_era - 719_468)
}

fn time_window_state(window: &TimeWindow, start_unix: u64) -> (bool, bool) {
    let minute_of_day = ((start_unix % 86_400) / 60) as u16;
    let days = (start_unix / 86_400) as i64;
    let weekday_monday_zero = (days + 3).rem_euclid(7);
    let weekday_ok = !window.weekdays_only || weekday_monday_zero < 5;
    let in_range = if window.start_minute_utc < window.end_minute_utc {
        minute_of_day >= window.start_minute_utc && minute_of_day < window.end_minute_utc
    } else {
        minute_of_day >= window.start_minute_utc || minute_of_day < window.end_minute_utc
    };
    (in_range, weekday_ok)
}

/// 按北京时间（UTC+8）判断请求开始日是否为中国法定节假日；
/// 日历未覆盖的年份返回 None，调用方必须按未知处理。
fn is_china_public_holiday(start_unix: u64) -> Option<bool> {
    let shifted = start_unix.checked_add(8 * 3_600)?;
    let days = i64::try_from(shifted / 86_400).ok()?;
    let (year, month, day) = civil_from_days(days);
    let calendar = CHINA_PUBLIC_HOLIDAYS
        .iter()
        .find(|calendar| calendar.year == year)?;
    let month_day = u32::from(month) * 100 + u32::from(day);
    Some(
        calendar
            .ranges
            .iter()
            .any(|&(start_month, start_day, end_month, end_day)| {
                let start = u32::from(start_month) * 100 + u32::from(start_day);
                let end = u32::from(end_month) * 100 + u32::from(end_day);
                month_day >= start && month_day <= end
            }),
    )
}

fn civil_from_days(days: i64) -> (i64, u8, u8) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    (year + i64::from(month <= 2), month as u8, day as u8)
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    use super::*;

    fn base_conditions(unix: u64) -> BillingConditions {
        BillingConditions {
            service_tier: Some(ServiceTier::Standard),
            cache_mode: Some(CacheMode::Implicit),
            request_start_unix_seconds: Some(unix),
            evaluation_unix_seconds: Some(unix),
            ..BillingConditions::default()
        }
    }

    fn record(input: u64, output: u64, read: u64, write: u64, write_1h: u64) -> UsageRecord {
        UsageRecord {
            input_tokens: Some(input),
            output_tokens: Some(output),
            cache_read_tokens: Some(read),
            cache_write_tokens: Some(write),
            cache_write_1h_tokens: Some(write_1h),
            reasoning_tokens: None,
            reported_cost_microusd: None,
        }
    }

    #[test]
    fn exact_lookup_and_expiry() {
        assert!(lookup(ProviderId::Anthropic, "claude-sonnet-4-5-20250929").is_some());
        assert!(lookup(ProviderId::OpenAiCompatible, "gpt-5").is_none());
        assert!(lookup(ProviderId::Anthropic, "claude-sonnet-latest").is_none());
        assert!(lookup(ProviderId::DeepSeek, "deepseek-chat").is_none());
        assert!(lookup(ProviderId::DeepSeek, "deepseek-flash").is_some());
        assert!(lookup(ProviderId::Gemini, "gemini-2.5-pro").is_none());
        assert!(lookup(ProviderId::Gemini, "gemini-3.1-pro-preview").is_some());
        let usage = record(1_000_000, 0, 0, 0, 0);
        let expired = 1_798_502_400 + 31 * 86_400;
        assert!(
            estimate_cost(
                ProviderId::Anthropic,
                "claude-sonnet-4-5-20250929",
                Some(&usage),
                &base_conditions(expired)
            )
            .is_none()
        );
    }

    #[test]
    fn invalid_calendar_dates_are_not_fresh() {
        assert!(parse_date_days("2024-02-29").is_some());
        assert!(parse_date_days("2026-02-29").is_none());
        assert!(parse_date_days("2026-02-31").is_none());
        assert!(parse_date_days("2026-04-31").is_none());
        assert!(parse_date_days("2026-13-01").is_none());
        assert!(parse_date_days("2026-00-10").is_none());
    }

    #[test]
    fn missing_conditions_and_provider_cost_zero() {
        let usage = record(1_000, 100, 0, 0, 0);
        let mut missing = base_conditions(1_798_502_400);
        missing.service_tier = None;
        assert!(
            estimate_cost(
                ProviderId::Anthropic,
                "claude-sonnet-4-5-20250929",
                Some(&usage),
                &missing
            )
            .is_none()
        );
        let zero = UsageRecord {
            reported_cost_microusd: Some(0),
            ..UsageRecord::default()
        };
        let cost = estimate_cost(
            ProviderId::OpenAiCompatible,
            "custom",
            Some(&zero),
            &BillingConditions::default(),
        )
        .unwrap();
        assert_eq!(cost.amount_microusd, 0);
        assert_eq!(cost.kind, CostKind::ProviderReported);
    }

    fn fresh_conditions() -> BillingConditions {
        base_conditions(1_798_502_400)
    }

    #[test]
    fn anthropic_split_and_missing_ttl() {
        let usage = record(1_000_000, 0, 0, 0, 0);
        let cost = estimate_cost(
            ProviderId::Anthropic,
            "claude-sonnet-4-5-20250929",
            Some(&usage),
            &fresh_conditions(),
        )
        .unwrap();
        assert_eq!(cost.amount_microusd, 3_000_000);
        assert_eq!(cost.kind, CostKind::LocalEstimate);
        assert_eq!(cost.verified_at.as_deref(), Some("2026-12-29"));
        assert_eq!(cost.currency, "USD");

        let mixed = record(1_000_000, 0, 100_000, 200_000, 50_000);
        let cost = estimate_cost(
            ProviderId::Anthropic,
            "claude-sonnet-4-5-20250929",
            Some(&mixed),
            &fresh_conditions(),
        )
        .unwrap();
        assert_eq!(cost.amount_microusd, 2_992_500);

        let mut no_split = usage.clone();
        no_split.cache_write_1h_tokens = None;
        assert!(
            estimate_cost(
                ProviderId::Anthropic,
                "claude-sonnet-4-5-20250929",
                Some(&no_split),
                &fresh_conditions()
            )
            .is_none()
        );

        let mut conflicting = record(1_000_000, 0, 0, 100_000, 0);
        conflicting.cache_write_1h_tokens = Some(100_001);
        assert!(
            estimate_cost(
                ProviderId::Anthropic,
                "claude-sonnet-4-5-20250929",
                Some(&conflicting),
                &fresh_conditions()
            )
            .is_none()
        );
    }

    #[test]
    fn openai_long_context_threshold_is_strict_and_reasoning_is_not_double_billed() {
        let at_threshold = record(272_000, 0, 0, 0, 0);
        let cost = estimate_cost(
            ProviderId::OpenAiChat,
            "gpt-5",
            Some(&at_threshold),
            &fresh_conditions(),
        )
        .unwrap();
        assert_eq!(cost.amount_microusd, 340_000);
        assert!(cost.conditions.iter().any(|value| value.contains("<=272k")));

        let above = record(272_001, 1_000_000, 0, 0, 0);
        let cost = estimate_cost(
            ProviderId::OpenAiResponses,
            "gpt-5",
            Some(&above),
            &fresh_conditions(),
        )
        .unwrap();
        assert_eq!(cost.amount_microusd, 680_003 + 15_000_000);
        assert!(
            cost.conditions
                .iter()
                .any(|value| value.contains("long_context"))
        );

        let mut reasoned = record(100_000, 1_000_000, 0, 0, 0);
        reasoned.reasoning_tokens = Some(500_000);
        let cost = estimate_cost(
            ProviderId::OpenAiChat,
            "gpt-5",
            Some(&reasoned),
            &fresh_conditions(),
        )
        .unwrap();
        assert_eq!(cost.amount_microusd, 10_125_000);
    }

    #[test]
    fn gemini_explicit_storage_requires_duration_and_cache_write() {
        let mut conditions = fresh_conditions();
        conditions.cache_mode = Some(CacheMode::Explicit);
        conditions.explicit_cache_storage_seconds = Some(3_600);
        let usage = record(1_000_000, 0, 0, 100_000, 0);
        let cost = estimate_cost(
            ProviderId::Gemini,
            "gemini-3.1-pro-preview",
            Some(&usage),
            &conditions,
        )
        .unwrap();
        assert_eq!(cost.amount_microusd, 4_000_000 + 450_000);
        assert!(
            cost.conditions
                .iter()
                .any(|value| value == "explicit_cache_storage_seconds:3600")
        );

        let mut missing_duration = conditions.clone();
        missing_duration.explicit_cache_storage_seconds = None;
        assert!(
            estimate_cost(
                ProviderId::Gemini,
                "gemini-3.1-pro-preview",
                Some(&usage),
                &missing_duration
            )
            .is_none()
        );

        let mut missing_write = usage.clone();
        missing_write.cache_write_tokens = None;
        assert!(
            estimate_cost(
                ProviderId::Gemini,
                "gemini-3.1-pro-preview",
                Some(&missing_write),
                &conditions
            )
            .is_none()
        );
    }

    #[test]
    fn gemini_implicit_cache_does_not_require_write_split() {
        let mut usage = record(1_000_000, 0, 100_000, 0, 0);
        usage.cache_write_tokens = None;
        usage.cache_write_1h_tokens = None;
        let cost = estimate_cost(
            ProviderId::Gemini,
            "gemini-3.1-pro-preview",
            Some(&usage),
            &fresh_conditions(),
        )
        .unwrap();
        // 1M input 触发 >200k 档：900k 未缓存输入 * $4 + 100k 缓存读取 * $0.40。
        assert_eq!(cost.amount_microusd, 3_600_000 + 40_000);
        assert!(
            !cost
                .conditions
                .iter()
                .any(|value| value.starts_with("explicit_cache_storage_seconds"))
        );
    }

    #[test]
    fn deepseek_peak_and_off_peak_require_request_start() {
        let usage = record(1_000_000, 0, 0, 0, 0);
        // 2027-01-04（周一）02:00 UTC，处于 01:00-04:00 高峰窗口。
        let peak = base_conditions(1_799_028_000);
        let cost =
            estimate_cost(ProviderId::DeepSeek, "deepseek-flash", Some(&usage), &peak).unwrap();
        assert_eq!(cost.amount_microusd, 300_000);

        // 同一周一 12:00 UTC 为优惠时段（高峰价 50%）。
        let off_peak = base_conditions(1_799_064_000);
        let cost = estimate_cost(
            ProviderId::DeepSeek,
            "deepseek-v4-pro",
            Some(&usage),
            &off_peak,
        )
        .unwrap();
        assert_eq!(cost.amount_microusd, 660_000);
        assert!(
            cost.conditions
                .iter()
                .any(|value| value.contains("off_peak"))
        );

        // 周日 02:00 UTC 虽落在高峰钟点内，仍按优惠时段计费。
        let weekend = base_conditions(1_798_941_600);
        let cost = estimate_cost(
            ProviderId::DeepSeek,
            "deepseek-flash",
            Some(&usage),
            &weekend,
        )
        .unwrap();
        assert_eq!(cost.amount_microusd, 150_000);

        let mut missing_start = fresh_conditions();
        missing_start.request_start_unix_seconds = None;
        assert!(
            estimate_cost(
                ProviderId::DeepSeek,
                "deepseek-flash",
                Some(&usage),
                &missing_start
            )
            .is_none()
        );
    }

    #[test]
    fn deepseek_china_public_holidays_use_beijing_date_and_fail_closed() {
        let usage = record(1_000_000, 0, 0, 0, 0);
        // 2026-02-17（周二）02:00 UTC 是春节假期，按北京时间当天判断为节假日。
        let mut holiday = base_conditions(1_771_293_600);
        holiday.evaluation_unix_seconds = Some(1_798_545_600);
        let cost = estimate_cost(
            ProviderId::DeepSeek,
            "deepseek-flash",
            Some(&usage),
            &holiday,
        )
        .unwrap();
        assert_eq!(cost.amount_microusd, 150_000);
        assert!(
            cost.conditions
                .iter()
                .any(|value| value.contains("off_peak"))
        );

        // 2027-01-04（周一）仍在高峰窗口，恢复标准价。
        let peak = base_conditions(1_799_028_000);
        let cost =
            estimate_cost(ProviderId::DeepSeek, "deepseek-flash", Some(&usage), &peak).unwrap();
        assert_eq!(cost.amount_microusd, 300_000);

        // 2028 年官方安排尚未公布：高峰窗口返回未知，非高峰时段仍可按优惠价确认。
        let mut uncovered_peak = base_conditions(1_830_477_600);
        uncovered_peak.evaluation_unix_seconds = Some(1_798_545_600);
        assert!(
            estimate_cost(
                ProviderId::DeepSeek,
                "deepseek-flash",
                Some(&usage),
                &uncovered_peak
            )
            .is_none()
        );
        let mut uncovered_off_peak = base_conditions(1_830_513_600);
        uncovered_off_peak.evaluation_unix_seconds = Some(1_798_545_600);
        let cost = estimate_cost(
            ProviderId::DeepSeek,
            "deepseek-flash",
            Some(&usage),
            &uncovered_off_peak,
        )
        .unwrap();
        assert_eq!(cost.amount_microusd, 150_000);
    }

    #[test]
    fn missing_conditions_and_token_splits_stay_unknown() {
        let usage = record(100_000, 10_000, 0, 0, 0);
        let mut no_tier = fresh_conditions();
        no_tier.service_tier = None;
        assert!(estimate_cost(ProviderId::OpenAiChat, "gpt-5", Some(&usage), &no_tier).is_none());
        let mut no_mode = fresh_conditions();
        no_mode.cache_mode = None;
        assert!(estimate_cost(ProviderId::OpenAiChat, "gpt-5", Some(&usage), &no_mode).is_none());

        let mut no_read = record(100_000, 10_000, 0, 0, 0);
        no_read.cache_read_tokens = None;
        assert!(
            estimate_cost(
                ProviderId::OpenAiChat,
                "gpt-5",
                Some(&no_read),
                &fresh_conditions()
            )
            .is_none()
        );

        let mut missing_input = record(0, 10_000, 0, 0, 0);
        missing_input.input_tokens = None;
        assert!(
            estimate_cost(
                ProviderId::OpenAiChat,
                "gpt-5",
                Some(&missing_input),
                &fresh_conditions()
            )
            .is_none()
        );

        let mut bad_reasoning = record(100_000, 10, 0, 0, 0);
        bad_reasoning.reasoning_tokens = Some(11);
        assert!(
            estimate_cost(
                ProviderId::OpenAiChat,
                "gpt-5",
                Some(&bad_reasoning),
                &fresh_conditions()
            )
            .is_none()
        );

        assert!(
            estimate_cost(ProviderId::OpenAiChat, "gpt-5", None, &fresh_conditions()).is_none()
        );
        assert!(
            estimate_cost(
                ProviderId::OpenAiChat,
                "gpt-5-latest",
                Some(&usage),
                &fresh_conditions()
            )
            .is_none()
        );
    }

    #[test]
    fn zero_token_and_zero_cost_are_known_values() {
        let zero_tokens = record(0, 0, 0, 0, 0);
        let cost = estimate_cost(
            ProviderId::OpenAiChat,
            "gpt-5",
            Some(&zero_tokens),
            &fresh_conditions(),
        )
        .unwrap();
        assert_eq!(cost.amount_microusd, 0);
        assert_eq!(cost.kind, CostKind::LocalEstimate);

        let reported_zero = UsageRecord {
            reported_cost_microusd: Some(0),
            input_tokens: Some(10),
            output_tokens: Some(5),
            ..UsageRecord::default()
        };
        let cost = estimate_cost(
            ProviderId::OpenAiCompatible,
            "custom-endpoint-model",
            Some(&reported_zero),
            &BillingConditions::default(),
        )
        .unwrap();
        assert_eq!(cost.amount_microusd, 0);
        assert_eq!(cost.kind, CostKind::ProviderReported);
        assert!(cost.verified_at.is_none());
    }

    #[test]
    fn provider_reported_nonzero_cost_wins_without_catalog_conditions() {
        let reported = UsageRecord {
            reported_cost_microusd: Some(123_456),
            ..UsageRecord::default()
        };
        let cost = estimate_cost(
            ProviderId::OpenAiCompatible,
            "custom-endpoint-model",
            Some(&reported),
            &BillingConditions::default(),
        )
        .unwrap();
        assert_eq!(cost.amount_microusd, 123_456);
        assert_eq!(cost.kind, CostKind::ProviderReported);
        assert_eq!(cost.source, "openai_compatible response usage cost");
        assert!(cost.verified_at.is_none());
        assert!(cost.conditions.is_empty());

        // 即使模型在目录中，provider 实际费用仍优先于本地估算。
        let known = UsageRecord {
            reported_cost_microusd: Some(7),
            input_tokens: Some(1_000_000),
            ..UsageRecord::default()
        };
        let cost = estimate_cost(
            ProviderId::Anthropic,
            "claude-sonnet-4-5-20250929",
            Some(&known),
            &fresh_conditions(),
        )
        .unwrap();
        assert_eq!(cost.amount_microusd, 7);
        assert_eq!(cost.kind, CostKind::ProviderReported);
    }

    #[test]
    fn missing_cache_write_split_stays_unknown_for_distinct_write_rates() {
        let mut usage = record(1_000_000, 100_000, 100_000, 100_000, 0);
        usage.cache_write_tokens = None;
        assert!(
            estimate_cost(
                ProviderId::Anthropic,
                "claude-sonnet-4-5-20250929",
                Some(&usage),
                &fresh_conditions()
            )
            .is_none()
        );

        // OpenAI gpt-5 的缓存写未单列且与输入同价，缺少拆分也不影响费用。
        let mut openai = record(100_000, 0, 0, 0, 0);
        openai.cache_write_tokens = None;
        openai.cache_write_1h_tokens = None;
        let cost = estimate_cost(
            ProviderId::OpenAiChat,
            "gpt-5",
            Some(&openai),
            &fresh_conditions(),
        )
        .unwrap();
        assert_eq!(cost.amount_microusd, 125_000);
    }
}
