use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderId {
    Claude,
    Codex,
    Antigravity,
}

impl ProviderId {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }

    pub fn all() -> [ProviderId; 3] {
        [
            ProviderId::Claude,
            ProviderId::Codex,
            ProviderId::Antigravity,
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowType {
    FiveHour,
    SevenDay,
    Daily,
    Monthly,
    Session,
    Weekly,
}

impl WindowType {
    /// Stable snake_case key (matches the serde name) used as the
    /// `snapshot_history.window_type` column value.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::FiveHour => "five_hour",
            Self::SevenDay => "seven_day",
            Self::Daily => "daily",
            Self::Monthly => "monthly",
            Self::Session => "session",
            Self::Weekly => "weekly",
        }
    }
}

/// One recorded utilization point for a provider window. `ts` and
/// `resets_at` are unix seconds.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistorySample {
    pub ts: i64,
    pub utilization: f64,
    pub used: Option<u64>,
    pub resets_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataSource {
    Oauth,
    Cookie,
    Cli,
    LocalLog,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DataProvenance {
    Official,
    Internal,
    #[default]
    DerivedLocal,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum UsageUnit {
    #[default]
    Tokens,
    Requests,
    Percent,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WindowAccuracy {
    #[default]
    Exact,
    Approximate,
    PercentOnly,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageWindow {
    #[serde(default)]
    pub quota_id: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub disabled: bool,
    pub window_type: WindowType,
    pub utilization: f64,
    pub used: Option<u64>,
    pub limit: Option<u64>,
    pub remaining: Option<u64>,
    pub resets_at: Option<DateTime<Utc>>,
    pub reset_countdown_secs: Option<i64>,
    #[serde(default)]
    pub unit: UsageUnit,
    #[serde(default)]
    pub accuracy: WindowAccuracy,
    #[serde(default)]
    pub note: Option<String>,
}

impl UsageWindow {
    /// True when the window belongs to a specific quota group or account, so its
    /// duration alone does not identify it.
    pub fn is_scoped(&self) -> bool {
        self.quota_id.is_some() || self.group.is_some() || self.account_id.is_some()
    }

    /// Stable identity for history and notification keys, scoped by provider.
    pub fn identity(&self, provider: ProviderId) -> String {
        serde_json::to_string(&(
            provider.as_str(),
            &self.account_id,
            &self.group,
            &self.quota_id,
            self.window_type.as_str(),
        ))
        .expect("serializable identity")
    }

    pub fn exact(
        window_type: WindowType,
        used: u64,
        limit: u64,
        resets_at: Option<DateTime<Utc>>,
        unit: UsageUnit,
    ) -> Self {
        Self::build(
            window_type,
            used,
            limit,
            resets_at,
            unit,
            WindowAccuracy::Exact,
            None,
        )
    }

    pub fn approximate(
        window_type: WindowType,
        used: u64,
        limit: u64,
        resets_at: Option<DateTime<Utc>>,
        unit: UsageUnit,
        note: impl Into<String>,
    ) -> Self {
        Self::build(
            window_type,
            used,
            limit,
            resets_at,
            unit,
            WindowAccuracy::Approximate,
            Some(note.into()),
        )
    }

    pub fn percent(
        window_type: WindowType,
        utilization: f64,
        resets_at: Option<DateTime<Utc>>,
        note: impl Into<String>,
    ) -> Self {
        Self {
            quota_id: None,
            group: None,
            account_id: None,
            disabled: false,
            window_type,
            utilization: utilization.clamp(0.0, 100.0),
            used: None,
            limit: None,
            remaining: None,
            resets_at,
            reset_countdown_secs: resets_at.map(|r| (r - Utc::now()).num_seconds()),
            unit: UsageUnit::Percent,
            accuracy: WindowAccuracy::PercentOnly,
            note: Some(note.into()),
        }
    }

    fn build(
        window_type: WindowType,
        used: u64,
        limit: u64,
        resets_at: Option<DateTime<Utc>>,
        unit: UsageUnit,
        accuracy: WindowAccuracy,
        note: Option<String>,
    ) -> Self {
        let utilization = if limit == 0 {
            0.0
        } else {
            (used as f64 * 100.0) / limit as f64
        };
        let remaining = Some(limit.saturating_sub(used));
        let reset_countdown_secs = resets_at.map(|r| (r - Utc::now()).num_seconds());
        Self {
            quota_id: None,
            group: None,
            account_id: None,
            disabled: false,
            window_type,
            utilization,
            used: Some(used),
            limit: Some(limit),
            remaining,
            resets_at,
            reset_countdown_secs,
            unit,
            accuracy,
            note,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CreditsInfo {
    pub balance_usd: Option<f64>,
    pub spent_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PlanInfo {
    pub tier: Option<String>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageSnapshot {
    pub provider: ProviderId,
    pub windows: Vec<UsageWindow>,
    pub credits: Option<CreditsInfo>,
    pub plan: Option<PlanInfo>,
    pub fetched_at: DateTime<Utc>,
    pub source: DataSource,
    #[serde(default)]
    pub provenance: DataProvenance,
    pub stale: bool,
}

impl UsageSnapshot {
    /// The one or two windows for compact displays. Grouped quotas give each
    /// group's tightest enabled window, most constrained first (or the two
    /// tightest when there is a single group); everything else keeps provider order. Mirrors `displayWindows` in the frontend.
    pub fn headline_windows(&self) -> Vec<&UsageWindow> {
        if !self.windows.iter().any(|w| w.group.is_some()) {
            return self.windows.iter().take(2).collect();
        }
        let mut sorted: Vec<&UsageWindow> = self.windows.iter().filter(|w| !w.disabled).collect();
        sorted.sort_by(|a, b| b.utilization.total_cmp(&a.utilization));
        let mut out: Vec<&UsageWindow> = Vec::new();
        if sorted.iter().all(|w| w.group == sorted[0].group) {
            sorted.truncate(2);
            return sorted;
        }
        for window in sorted {
            if out.len() < 2 && !out.iter().any(|w| w.group == window.group) {
                out.push(window);
            }
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostEntry {
    pub date: String,
    pub provider: ProviderId,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    /// Part of `cache_write_tokens` written with a 1-hour lifetime (Claude).
    #[serde(default)]
    pub cache_write_1h_tokens: u64,
    pub estimated_cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrendPoint {
    pub date: String,
    pub cost_usd: f64,
    pub total_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrendData {
    pub provider: ProviderId,
    pub days: u32,
    pub points: Vec<TrendPoint>,
    pub total_cost_usd: f64,
    pub total_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelBreakdownEntry {
    pub provider: ProviderId,
    pub model: String,
    pub days: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub total_tokens: u64,
    pub estimated_cost_usd: f64,
    /// Saved by prompt caching versus paying the full input rate.
    #[serde(default)]
    pub cache_savings_usd: f64,
    /// Whether the cost uses a listed price, a guess, or none.
    #[serde(default)]
    pub price_status: crate::pricing::PriceStatus,
}

/// Is prompt caching paying off? Month-to-date spend with and without caching,
/// the real 7-day hit rate, and the hit rate caching has to beat.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheInsights {
    pub provider: ProviderId,
    /// What this month actually cost, with caching.
    pub month_cost_usd: f64,
    /// The same month's tokens billed at the full input rate, with no cache.
    pub month_uncached_cost_usd: f64,
    /// Cache reads over prompt tokens across the last 7 UTC days; `None` with no prompt tokens.
    pub hit_ratio_7d: Option<f64>,
    /// Hit rate above which caching beats not caching; `None` when no model rates are known.
    pub break_even_hit_ratio: Option<f64>,
    /// Prompt tokens per UTC day for the last 7 days, oldest first.
    pub daily_prompt_tokens_7d: Vec<u64>,
    /// Prompt-token-weighted `(input, cache_read, cache_write)` USD per 1M over the last 7 days.
    pub rates_per_m: Option<(f64, f64, f64)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentActivityEntry {
    pub provider: ProviderId,
    pub prompt: String,
    pub response: Option<String>,
    pub timestamp: DateTime<Utc>,
    pub session_id: Option<String>,
    pub terminal_label: Option<String>,
    pub cwd: Option<String>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertSeverity {
    Warning,
    High,
    Critical,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageAlert {
    #[serde(default)]
    pub quota_id: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    pub provider: ProviderId,
    pub window_type: WindowType,
    pub utilization: f64,
    pub threshold_percent: u8,
    pub severity: AlertSeverity,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageReport {
    pub generated_at: DateTime<Utc>,
    pub snapshots: Vec<UsageSnapshot>,
    pub alerts: Vec<UsageAlert>,
    pub model_breakdowns: Vec<ModelBreakdownEntry>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderHealth {
    Active,
    Waiting,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderStatus {
    pub provider: ProviderId,
    pub health: ProviderHealth,
    pub message: String,
    pub checked_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RefreshCadence {
    Manual,
    Every30s,
    Every1m,
    Every2m,
    Every5m,
    Every15m,
}

impl RefreshCadence {
    pub fn seconds(self) -> Option<u64> {
        match self {
            Self::Manual => None,
            Self::Every30s => Some(30),
            Self::Every1m => Some(60),
            Self::Every2m => Some(120),
            Self::Every5m => Some(300),
            Self::Every15m => Some(900),
        }
    }
}
