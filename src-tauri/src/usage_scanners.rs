use crate::usage::models::{ProviderId, RecentActivityEntry};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, UNIX_EPOCH};

/// Key into the activity cache: provider plus the requested row limit (since
/// callers ask for different windows, e.g. 25 for the widget vs. 120 for the
/// projects view).
type ActivityCacheKey = (ProviderId, usize);

/// Value stored alongside each key: when the entry was filled, plus the
/// pre-computed activity rows ready to hand back to the caller.
type ActivityCacheValue = (Instant, Vec<RecentActivityEntry>);

/// In-memory cache for `scan_recent_activity`. Entries older than
/// [`ACTIVITY_CACHE_TTL_SECS`] are considered stale and re-scanned on access.
type ActivityCache = Mutex<HashMap<ActivityCacheKey, ActivityCacheValue>>;

static ACTIVITY_CACHE: OnceLock<ActivityCache> = OnceLock::new();

const ACTIVITY_CACHE_TTL_SECS: u64 = 5;

fn activity_cache() -> &'static ActivityCache {
    ACTIVITY_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Clear cached activity results for all providers. Called after refreshes
/// so the next activity query returns fresh data.
pub fn invalidate_activity_cache() {
    if let Ok(mut cache) = activity_cache().lock() {
        cache.clear();
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct CodexAuthBridge {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
    pub token_type: Option<String>,
    pub account_id: Option<String>,
    pub auth_mode: Option<String>,
    pub openai_api_key: Option<String>,
    pub expires_at: Option<u64>,
    pub last_refresh: Option<String>,
    pub source_path: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ClaudeOauthCredentials {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub scopes: Vec<String>,
    pub expires_at: Option<u64>,
    pub source_path: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct CodexDailyUsagePoint {
    pub day: String,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct CodexModelDailyUsagePoint {
    pub day: String,
    pub model: String,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ClaudeCostSnapshot {
    pub source: String,
    pub input_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub total_cost_usd: f64,
    pub files_scanned: u64,
    pub deduped_chunks: u64,
    pub scan_errors: Vec<String>,
    pub last_scan_at: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ClaudeDailyUsagePoint {
    pub day: String,
    pub input_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ClaudeModelDailyUsagePoint {
    pub day: String,
    pub model: String,
    pub input_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
    /// Part of `cache_creation_input_tokens` written with a 1-hour lifetime.
    #[serde(default)]
    pub cache_creation_1h_input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Clone, Debug)]
struct AntigravityLogFile {
    terminal_label: String,
    path: PathBuf,
}

#[derive(Clone, Debug, Default)]
struct CodexRunningTotals {
    input: u64,
    cached_input: u64,
    output: u64,
}

#[derive(Clone, Debug, Default)]
struct CodexContribution {
    session_id: Option<String>,
    cwd: Option<String>,
    first_ts: Option<i64>,
    last_ts: Option<i64>,
    model_hint: Option<String>,
    input: u64,
    cached_input: u64,
    output: u64,
    total: u64,
    cost: f64,
    daily: HashMap<String, CodexDailyUsagePoint>,
    daily_by_model: HashMap<String, CodexModelDailyUsagePoint>,
    is_archived: bool,
    mtime_ms: u64,
}

#[derive(Clone, Debug, Default)]
struct CodexFileCache {
    mtime_ms: u64,
    size: u64,
    parsed_bytes: u64,
    last_model: Option<String>,
    session_id: Option<String>,
    last_totals: CodexRunningTotals,
    contribution: CodexContribution,
}

#[derive(Default)]
struct CodexScannerCache {
    files: HashMap<String, CodexFileCache>,
}

#[derive(Clone, Debug, Default)]
struct ClaudeContribution {
    session_id: Option<String>,
    cwd: Option<String>,
    first_ts: Option<i64>,
    last_ts: Option<i64>,
    input: u64,
    cache_read_input: u64,
    cache_creation_input: u64,
    output: u64,
    total: u64,
    cost: f64,
    daily: HashMap<String, ClaudeDailyUsagePoint>,
    daily_by_model: HashMap<String, ClaudeModelDailyUsagePoint>,
    deduped_chunks: u64,
}

/// Token values previously added for a given streaming message,
/// so that when a later chunk arrives we can subtract the old and add the new.
#[derive(Clone, Debug, Default)]
struct ClaudeStreamEntry {
    input: u64,
    cache_read: u64,
    cache_create: u64,
    cache_create_1h: u64,
    output: u64,
    cost: f64,
    day: String,
    model: String,
}

#[derive(Clone, Debug, Default)]
struct ClaudeFileCache {
    mtime_ms: u64,
    size: u64,
    parsed_bytes: u64,
    contribution: ClaudeContribution,
    seen_stream_ids: HashMap<String, ClaudeStreamEntry>,
}

#[derive(Default)]
struct ClaudeScannerCache {
    files: HashMap<String, ClaudeFileCache>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct AntigravityDailyUsagePoint {
    pub day: String,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct AntigravityModelDailyUsagePoint {
    pub day: String,
    pub model: String,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Clone, Debug, Default)]
struct AntigravityContribution {
    input: u64,
    cache_read: u64,
    output: u64,
    total: u64,
    cost: f64,
    daily: HashMap<String, AntigravityDailyUsagePoint>,
    daily_by_model: HashMap<String, AntigravityModelDailyUsagePoint>,
}

#[derive(Clone, Debug, Default)]
struct AntigravityFileCache {
    mtime_ms: u64,
    size: u64,
    parsed_bytes: u64,
    contribution: AntigravityContribution,
}

#[derive(Default)]
struct AntigravityScannerCache {
    files: HashMap<String, AntigravityFileCache>,
}

static CODEX_CACHE: OnceLock<Mutex<CodexScannerCache>> = OnceLock::new();
static CLAUDE_CACHE: OnceLock<Mutex<ClaudeScannerCache>> = OnceLock::new();
static ANTIGRAVITY_CACHE: OnceLock<Mutex<AntigravityScannerCache>> = OnceLock::new();

pub fn read_codex_auth_bridge() -> CodexAuthBridge {
    let Some(home) = dirs::home_dir() else {
        return CodexAuthBridge::default();
    };
    let path = home.join(".codex").join("auth.json");
    let Ok(file) = File::open(&path) else {
        return CodexAuthBridge::default();
    };
    let Ok(json) = serde_json::from_reader::<_, Value>(file) else {
        return CodexAuthBridge::default();
    };

    CodexAuthBridge {
        access_token: pick_first_str(
            &json,
            &[
                &["tokens", "access_token"],
                &["access_token"],
                &["token"],
                &["auth", "access_token"],
            ],
        )
        .unwrap_or_default(),
        refresh_token: pick_first_str(&json, &[&["tokens", "refresh_token"], &["refresh_token"]]),
        id_token: pick_first_str(&json, &[&["tokens", "id_token"], &["id_token"]]),
        token_type: pick_first_str(&json, &[&["tokens", "token_type"], &["token_type"]]),
        account_id: pick_first_str(
            &json,
            &[&["account_id"], &["user", "id"], &["tokens", "account_id"]],
        ),
        auth_mode: pick_first_str(&json, &[&["auth_mode"], &["auth", "mode"], &["mode"]]),
        openai_api_key: pick_first_str(
            &json,
            &[
                &["OPENAI_API_KEY"],
                &["openai_api_key"],
                &["auth", "OPENAI_API_KEY"],
            ],
        ),
        expires_at: pick_first_u64(
            &json,
            &[&["tokens", "expires_at"], &["expires_at"], &["exp"]],
        ),
        last_refresh: pick_first_str(&json, &[&["last_refresh"], &["auth", "last_refresh"]]),
        source_path: path.display().to_string(),
    }
}

pub fn read_claude_oauth_credentials() -> ClaudeOauthCredentials {
    for root in resolve_claude_config_roots() {
        let path = root.join(".credentials.json");
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let Ok(json) = serde_json::from_reader::<_, Value>(file) else {
            continue;
        };

        let scopes = pick_first_array_strings(
            &json,
            &[
                &["claudeAiOauth", "scopes"],
                &["scopes"],
                &["scope"],
                &["oauth", "scopes"],
            ],
        );
        return ClaudeOauthCredentials {
            access_token: pick_first_str(
                &json,
                &[
                    &["claudeAiOauth", "accessToken"],
                    &["claudeAiOauth", "access_token"],
                    &["access_token"],
                    &["accessToken"],
                    &["oauth", "access_token"],
                ],
            )
            .unwrap_or_default(),
            refresh_token: pick_first_str(
                &json,
                &[
                    &["claudeAiOauth", "refreshToken"],
                    &["claudeAiOauth", "refresh_token"],
                    &["refresh_token"],
                    &["refreshToken"],
                    &["oauth", "refresh_token"],
                ],
            ),
            scopes,
            expires_at: pick_first_u64(
                &json,
                &[
                    &["claudeAiOauth", "expiresAt"],
                    &["claudeAiOauth", "expires_at"],
                    &["expires_at"],
                    &["expiresAt"],
                    &["exp"],
                ],
            ),
            source_path: path.display().to_string(),
        };
    }

    ClaudeOauthCredentials::default()
}

pub fn scan_codex_daily_usage() -> Vec<CodexDailyUsagePoint> {
    let cache = CODEX_CACHE.get_or_init(|| Mutex::new(CodexScannerCache::default()));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.refresh_codex();
    guard.codex_daily()
}

pub fn scan_codex_model_daily_usage() -> Vec<CodexModelDailyUsagePoint> {
    let cache = CODEX_CACHE.get_or_init(|| Mutex::new(CodexScannerCache::default()));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.refresh_codex();
    guard.codex_model_daily()
}

pub fn scan_claude_cost_snapshot() -> ClaudeCostSnapshot {
    let cache = CLAUDE_CACHE.get_or_init(|| Mutex::new(ClaudeScannerCache::default()));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.refresh_claude();
    guard.claude_snapshot()
}

pub fn scan_claude_daily_usage() -> Vec<ClaudeDailyUsagePoint> {
    let cache = CLAUDE_CACHE.get_or_init(|| Mutex::new(ClaudeScannerCache::default()));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.refresh_claude();
    guard.claude_daily()
}

pub fn scan_claude_model_daily_usage() -> Vec<ClaudeModelDailyUsagePoint> {
    let cache = CLAUDE_CACHE.get_or_init(|| Mutex::new(ClaudeScannerCache::default()));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.refresh_claude();
    guard.claude_model_daily()
}

#[allow(dead_code)] // Retained for local token analytics; subscription quotas are separate.
pub fn scan_antigravity_daily_usage() -> Vec<AntigravityDailyUsagePoint> {
    let cache = ANTIGRAVITY_CACHE.get_or_init(|| Mutex::new(AntigravityScannerCache::default()));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.refresh_antigravity();
    guard.antigravity_daily()
}

pub fn scan_antigravity_model_daily_usage() -> Vec<AntigravityModelDailyUsagePoint> {
    let cache = ANTIGRAVITY_CACHE.get_or_init(|| Mutex::new(AntigravityScannerCache::default()));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.refresh_antigravity();
    guard.antigravity_model_daily()
}

/// Token usage and cost of one CLI session (one log file), restricted to the
/// days in the requested window. Token columns follow Claude's convention:
/// `input_tokens` excludes cache reads, so for Codex the cached part of its
/// input is moved into `cache_read_tokens`.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SessionUsage {
    pub provider: ProviderId,
    pub session_id: String,
    pub cwd: Option<String>,
    pub first_ts: Option<i64>,
    pub last_ts: Option<i64>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
    /// Distinct models with their cost in the window, highest cost first.
    pub models: Vec<ModelCost>,
    pub today_cost_usd: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ModelCost {
    pub model: String,
    pub cost_usd: f64,
}

/// Turn accumulated per-model costs into a list ordered by cost, then name.
pub fn sorted_model_costs(model_costs: HashMap<String, f64>) -> Vec<ModelCost> {
    let mut models: Vec<ModelCost> = model_costs
        .into_iter()
        .map(|(model, cost_usd)| ModelCost { model, cost_usd })
        .collect();
    models.sort_by(|a, b| {
        b.cost_usd
            .total_cmp(&a.cost_usd)
            .then_with(|| a.model.cmp(&b.model))
    });
    models
}

impl SessionUsage {
    fn new(
        provider: ProviderId,
        session_id: String,
        cwd: Option<String>,
        first_ts: Option<i64>,
        last_ts: Option<i64>,
    ) -> Self {
        Self {
            provider,
            session_id,
            cwd,
            first_ts,
            last_ts,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            total_tokens: 0,
            cost_usd: 0.0,
            models: Vec::new(),
            today_cost_usd: 0.0,
        }
    }

    fn finish(mut self, model_costs: HashMap<String, f64>) -> Option<Self> {
        if self.total_tokens == 0 {
            return None;
        }
        self.models = sorted_model_costs(model_costs);
        Some(self)
    }
}

/// Per-session usage for Claude and Codex over days `since_day..=today`
/// (`YYYY-MM-DD`, UTC — the same bucketing the scanners use). Sorted by most
/// recent activity first. Antigravity logs carry no working directory, so it
/// has no session attribution.
pub fn scan_session_usage(since_day: &str, today: &str) -> Vec<SessionUsage> {
    let mut out = Vec::new();

    {
        let cache = CLAUDE_CACHE.get_or_init(|| Mutex::new(ClaudeScannerCache::default()));
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.refresh_claude();
        // Subagent transcripts (`<session>/subagents/agent-*.jsonl`) carry the
        // parent's sessionId; merge them into one row per session so counts
        // and UI keys stay unique.
        let mut by_session = HashMap::<String, (SessionUsage, HashMap<String, f64>)>::new();
        for (key, file) in &guard.files {
            let c = &file.contribution;
            let session_id = c.session_id.clone().unwrap_or_else(|| {
                Path::new(key)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(key)
                    .to_string()
            });
            let (session, model_costs) =
                by_session.entry(session_id.clone()).or_insert_with(|| {
                    (
                        SessionUsage::new(ProviderId::Claude, session_id, None, None, None),
                        HashMap::new(),
                    )
                });
            if session.cwd.is_none() {
                session.cwd = c.cwd.clone();
            }
            session.first_ts = match (session.first_ts, c.first_ts) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            session.last_ts = session.last_ts.max(c.last_ts);
            for point in c
                .daily_by_model
                .values()
                .filter(|p| p.day.as_str() >= since_day)
            {
                session.input_tokens += point.input_tokens;
                session.output_tokens += point.output_tokens;
                session.cache_read_tokens += point.cache_read_input_tokens;
                session.cache_write_tokens += point.cache_creation_input_tokens;
                session.total_tokens += point.total_tokens;
                session.cost_usd += point.cost_usd;
                if point.day == today {
                    session.today_cost_usd += point.cost_usd;
                }
                *model_costs.entry(point.model.clone()).or_default() += point.cost_usd;
            }
        }
        for (session, model_costs) in by_session.into_values() {
            out.extend(session.finish(model_costs));
        }
    }

    {
        let cache = CODEX_CACHE.get_or_init(|| Mutex::new(CodexScannerCache::default()));
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.refresh_codex();
        let contributions = dedupe_codex_contributions(
            guard
                .files
                .values()
                .map(|f| f.contribution.clone())
                .collect(),
        );
        for (i, c) in contributions.into_iter().enumerate() {
            let session_id = c.session_id.clone().unwrap_or_else(|| format!("codex-{i}"));
            let mut session = SessionUsage::new(
                ProviderId::Codex,
                session_id,
                c.cwd.clone(),
                c.first_ts,
                c.last_ts,
            );
            let mut model_costs = HashMap::<String, f64>::new();
            for point in c
                .daily_by_model
                .values()
                .filter(|p| p.day.as_str() >= since_day)
            {
                session.input_tokens +=
                    point.input_tokens.saturating_sub(point.cached_input_tokens);
                session.cache_read_tokens += point.cached_input_tokens;
                session.output_tokens += point.output_tokens;
                session.total_tokens += point.total_tokens;
                session.cost_usd += point.cost_usd;
                if point.day == today {
                    session.today_cost_usd += point.cost_usd;
                }
                *model_costs.entry(point.model.clone()).or_default() += point.cost_usd;
            }
            out.extend(session.finish(model_costs));
        }
    }

    out.sort_by_key(|s| std::cmp::Reverse(s.last_ts));
    out
}

pub fn scan_recent_activity(provider: ProviderId, limit: usize) -> Vec<RecentActivityEntry> {
    // Return cached result if fresh enough.
    if let Ok(cache) = activity_cache().lock() {
        if let Some((ts, entries)) = cache.get(&(provider, limit)) {
            if ts.elapsed().as_secs() < ACTIVITY_CACHE_TTL_SECS {
                return entries.clone();
            }
        }
    }

    let result = match provider {
        ProviderId::Codex => scan_codex_recent_activity(limit),
        ProviderId::Claude => scan_claude_recent_activity(limit),
        ProviderId::Antigravity => scan_antigravity_recent_activity(limit),
    };

    // Store in cache.
    if let Ok(mut cache) = activity_cache().lock() {
        cache.insert((provider, limit), (Instant::now(), result.clone()));
    }

    result
}

fn scan_codex_recent_activity(limit: usize) -> Vec<RecentActivityEntry> {
    let mut out = Vec::<RecentActivityEntry>::new();

    for path in discover_codex_jsonl_files() {
        let Ok(file) = File::open(path) else {
            continue;
        };
        let reader = BufReader::new(file);
        let mut session_id: Option<String> = None;
        let mut current_cwd: Option<String> = None;
        let mut current_model: Option<String> = None;
        let mut pending: Option<RecentActivityEntry> = None;

        for line in reader.lines().map_while(Result::ok) {
            let Ok(json) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let entry_type = json
                .get("type")
                .and_then(|value| value.as_str())
                .unwrap_or("");

            if entry_type == "session_meta" {
                session_id = pick_first_str(
                    &json,
                    &[&["session_id"], &["payload", "id"], &["session", "id"]],
                )
                .or(session_id);
                current_cwd =
                    pick_first_str(&json, &[&["cwd"], &["payload", "cwd"]]).or(current_cwd);
                continue;
            }

            if entry_type == "turn_context" {
                current_cwd = pick_first_str(&json, &[&["payload", "cwd"]]).or(current_cwd);
                current_model = extract_codex_recent_model(&json).or(current_model.clone());
                continue;
            }

            if entry_type == "event_msg" {
                match json
                    .get("payload")
                    .and_then(|payload| payload.get("type"))
                    .and_then(|value| value.as_str())
                {
                    Some("user_message") => {
                        push_recent_entry(&mut out, pending.take());
                        let Some(prompt) = pick_first_str(&json, &[&["payload", "message"]])
                            .map(|value| normalize_recent_prompt(&value))
                        else {
                            continue;
                        };
                        if prompt.is_empty() {
                            continue;
                        }

                        let timestamp = pick_first_str(&json, &[&["timestamp"]])
                            .and_then(|value| timestamp_from_iso(&value))
                            .unwrap_or_else(chrono::Utc::now);
                        let terminal_label =
                            current_cwd.as_deref().and_then(terminal_label_from_cwd);

                        pending = Some(RecentActivityEntry {
                            provider: ProviderId::Codex,
                            prompt,
                            response: None,
                            timestamp,
                            session_id: session_id.clone(),
                            terminal_label,
                            cwd: current_cwd.clone(),
                            model: current_model.clone(),
                        });
                    }
                    Some("agent_message") => {
                        if let Some(entry) = pending.as_mut() {
                            let timestamp = pick_first_str(&json, &[&["timestamp"]])
                                .and_then(|value| timestamp_from_iso(&value));
                            let response = pick_first_str(&json, &[&["payload", "message"]])
                                .map(|value| normalize_recent_prompt(&value));
                            update_recent_response(entry, response, timestamp);
                        }
                    }
                    _ => {}
                }
                continue;
            }

            if entry_type == "response_item"
                && json
                    .get("payload")
                    .and_then(|payload| payload.get("type"))
                    .and_then(|value| value.as_str())
                    == Some("message")
                && json
                    .get("payload")
                    .and_then(|payload| payload.get("role"))
                    .and_then(|value| value.as_str())
                    == Some("assistant")
            {
                let Some(entry) = pending.as_mut() else {
                    continue;
                };
                let response = extract_codex_assistant_text(&json);
                let timestamp = pick_first_str(&json, &[&["timestamp"]])
                    .and_then(|value| timestamp_from_iso(&value));
                update_recent_response(entry, response, timestamp);
                if entry.model.is_none() {
                    entry.model = current_model.clone();
                }
            }
        }

        push_recent_entry(&mut out, pending);
    }

    sort_and_limit_recent(out, limit)
}

fn scan_claude_recent_activity(limit: usize) -> Vec<RecentActivityEntry> {
    let mut files = Vec::<PathBuf>::new();
    for root in resolve_claude_project_roots() {
        collect_jsonl_recursive(&root, &mut files);
    }

    let mut out = Vec::<RecentActivityEntry>::new();
    for path in files {
        let Ok(file) = File::open(path) else {
            continue;
        };
        // Stream lines straight into the collector instead of materialising
        // every line of a (possibly multi-hundred-MB) transcript as Values.
        let messages = BufReader::new(file)
            .lines()
            .map_while(Result::ok)
            .filter_map(|line| serde_json::from_str::<Value>(&line).ok());

        out.extend(collect_claude_recent_entries(messages));
    }

    sort_and_limit_recent(out, limit)
}

fn scan_antigravity_recent_activity(limit: usize) -> Vec<RecentActivityEntry> {
    let mut out = Vec::<RecentActivityEntry>::new();

    for file in discover_antigravity_log_files() {
        let Some(root) = file.path.parent() else {
            continue;
        };
        let mut found_chat_history = false;

        for path in discover_antigravity_chat_files(root) {
            found_chat_history = true;
            let Ok(handle) = File::open(path) else {
                continue;
            };
            let Ok(json) = serde_json::from_reader::<_, Value>(BufReader::new(handle)) else {
                continue;
            };
            out.extend(collect_antigravity_recent_entries(
                &json,
                file.terminal_label.clone(),
            ));
        }

        if !found_chat_history {
            let chat_models = read_antigravity_chat_model_lookup(root);
            let Ok(handle) = File::open(&file.path) else {
                continue;
            };
            let Ok(json) = serde_json::from_reader::<_, Value>(BufReader::new(handle)) else {
                continue;
            };
            let Some(items) = json.as_array() else {
                continue;
            };

            for item in items {
                // VERIFY against real Antigravity install: generic but plausible parsing
                if item.get("type").and_then(|v| v.as_str()) != Some("user") {
                    continue;
                }

                let Some(prompt) = pick_first_str(item, &[&["message"], &["prompt"], &["input"]])
                else {
                    continue;
                };
                let prompt = normalize_recent_prompt(&prompt);
                if prompt.is_empty() {
                    continue;
                }

                let timestamp = pick_first_str(item, &[&["timestamp"]])
                    .and_then(|value| timestamp_from_iso(&value))
                    .unwrap_or_else(chrono::Utc::now);
                let session_id = pick_first_str(item, &[&["sessionId"], &["session_id"], &["id"]]);
                let message_id = pick_first_u64(item, &[&["messageId"], &["index"]]);
                let model = session_id
                    .as_ref()
                    .zip(message_id)
                    .and_then(|(sid, idx)| chat_models.get(&(sid.clone(), idx)).cloned());

                out.push(RecentActivityEntry {
                    provider: ProviderId::Antigravity,
                    prompt,
                    response: None,
                    timestamp,
                    session_id,
                    terminal_label: Some(file.terminal_label.clone()),
                    cwd: None,
                    model,
                });
            }
        }
    }

    sort_and_limit_recent(out, limit)
}

fn discover_antigravity_log_files() -> Vec<AntigravityLogFile> {
    let mut roots = Vec::new();

    // 1. System-specific AppData / Application Support / config paths
    if let Some(data_dir) = dirs::data_dir() {
        roots.push(data_dir.join("Antigravity").join("logs"));
        roots.push(data_dir.join("Antigravity IDE").join("logs"));
    }

    // 2. Home directory fallbacks
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join(".antigravity").join("logs"));
        roots.push(home.join(".gemini").join("antigravity-cli").join("logs"));
        roots.push(home.join(".gemini").join("tmp"));
        #[cfg(target_os = "macos")]
        {
            roots.push(
                home.join("Library")
                    .join("Application Support")
                    .join("Antigravity")
                    .join("logs"),
            );
            roots.push(
                home.join("Library")
                    .join("Application Support")
                    .join("Antigravity IDE")
                    .join("logs"),
            );
        }
    }

    // Deduplicate and filter existing directories
    let mut unique_roots = std::collections::HashSet::new();
    let mut out = Vec::<AntigravityLogFile>::new();

    for root in roots {
        if !root.exists() || !root.is_dir() {
            continue;
        }
        if !unique_roots.insert(root.clone()) {
            continue;
        }

        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };

        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            let log_path = path.join("logs.json");
            if !log_path.exists() {
                continue;
            }

            let Some(terminal_label) = path
                .file_name()
                .and_then(|value| value.to_str())
                .map(ToOwned::to_owned)
            else {
                continue;
            };
            out.push(AntigravityLogFile {
                terminal_label,
                path: log_path,
            });
        }
    }
    out
}

fn discover_antigravity_chat_files(root: &Path) -> Vec<PathBuf> {
    let chats_dir = root.join("chats");
    let Ok(entries) = std::fs::read_dir(chats_dir) else {
        return Vec::new();
    };

    let mut out = Vec::<PathBuf>::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() {
            continue;
        }
        let ext = path.extension().and_then(|value| value.to_str());
        if ext != Some("json") && ext != Some("jsonl") {
            continue;
        }
        out.push(path);
    }
    out
}

fn prompt_text_from_claude_message(json: &Value) -> Option<String> {
    let content = json
        .get("message")
        .and_then(|message| message.get("content"))?;
    if let Some(text) = content.as_str() {
        return Some(text.to_string());
    }

    let items = content.as_array()?;
    let mut segments = Vec::<String>::new();
    for item in items {
        if item.get("type").and_then(|value| value.as_str()) != Some("text") {
            continue;
        }
        if let Some(text) = item.get("text").and_then(|value| value.as_str()) {
            let normalized = normalize_recent_prompt(text);
            if !normalized.is_empty() {
                segments.push(normalized);
            }
        }
    }

    if segments.is_empty() {
        None
    } else {
        Some(segments.join(" "))
    }
}

fn collect_claude_recent_entries<I>(messages: I) -> Vec<RecentActivityEntry>
where
    I: IntoIterator,
    I::Item: std::borrow::Borrow<Value>,
{
    use std::borrow::Borrow;
    let mut out = Vec::<RecentActivityEntry>::new();
    let mut pending: Option<RecentActivityEntry> = None;

    // Claude sessions often emit several assistant records per turn
    // (thinking, tool use, then a visible text reply). Keep the latest
    // visible assistant text attached to the most recent user prompt.
    for item in messages {
        let json: &Value = item.borrow();
        match json.get("type").and_then(|value| value.as_str()) {
            Some("user") => {
                let Some(prompt) = prompt_text_from_claude_message(json) else {
                    continue;
                };
                let prompt = normalize_recent_prompt(&prompt);
                if prompt.is_empty() {
                    continue;
                }

                push_recent_entry(&mut out, pending.take());
                let timestamp = pick_first_str(json, &[&["timestamp"], &["message", "created_at"]])
                    .and_then(|value| timestamp_from_iso(&value))
                    .unwrap_or_else(chrono::Utc::now);
                let cwd = pick_first_str(json, &[&["cwd"]]);

                pending = Some(RecentActivityEntry {
                    provider: ProviderId::Claude,
                    prompt,
                    response: None,
                    timestamp,
                    session_id: pick_first_str(json, &[&["sessionId"], &["session_id"]]),
                    terminal_label: cwd.as_deref().and_then(terminal_label_from_cwd),
                    cwd,
                    model: None,
                });
            }
            Some("assistant") => {
                let Some(entry) = pending.as_mut() else {
                    continue;
                };
                if let Some(model) = extract_claude_message_model(json) {
                    entry.model = Some(model);
                }
                let timestamp = pick_first_str(json, &[&["timestamp"], &["message", "created_at"]])
                    .and_then(|value| timestamp_from_iso(&value));
                let response = assistant_text_from_claude_message(json);
                update_recent_response(entry, response, timestamp);
            }
            _ => {}
        }
    }

    push_recent_entry(&mut out, pending);
    out
}

fn extract_cwd_from_antigravity_session(v: &Value, project_name: &str) -> Option<String> {
    fn search(val: &Value, proj_name_lower: &str) -> Option<String> {
        match val {
            Value::String(s) => {
                let normalized = s.replace('\\', "/");
                // ASCII-only lowercasing keeps byte offsets identical to
                // `normalized`/`s`; full Unicode lowercasing can shrink or
                // grow chars (e.g. KELVIN SIGN) and make the slice below
                // land off a char boundary and panic.
                let norm_lower = normalized.to_ascii_lowercase();
                if let Some(idx) = norm_lower.find(proj_name_lower) {
                    let before_ok = idx == 0 || normalized[..idx].ends_with('/');
                    let is_absolute = normalized.starts_with('/')
                        || (normalized.len() >= 3
                            && normalized.chars().nth(1) == Some(':')
                            && normalized.chars().nth(2) == Some('/'));

                    if before_ok && is_absolute {
                        let end_idx = idx + proj_name_lower.len();
                        return s.get(..end_idx).map(str::to_string);
                    }
                }
                None
            }
            Value::Object(map) => {
                for value in map.values() {
                    if let Some(res) = search(value, proj_name_lower) {
                        return Some(res);
                    }
                }
                None
            }
            Value::Array(arr) => {
                for value in arr {
                    if let Some(res) = search(value, proj_name_lower) {
                        return Some(res);
                    }
                }
                None
            }
            _ => None,
        }
    }

    let proj_name_lower = project_name.to_ascii_lowercase();
    search(v, &proj_name_lower)
}

fn collect_antigravity_recent_entries(
    session: &Value,
    terminal_label: String,
) -> Vec<RecentActivityEntry> {
    let Some(messages) = session.get("messages").and_then(|value| value.as_array()) else {
        return Vec::new();
    };

    let session_id = pick_first_str(session, &[&["sessionId"], &["id"]]);
    let cwd = extract_cwd_from_antigravity_session(session, &terminal_label);
    let mut out = Vec::<RecentActivityEntry>::new();
    let mut pending: Option<RecentActivityEntry> = None;

    for message in messages {
        match message.get("type").and_then(|value| value.as_str()) {
            Some("user") => {
                let Some(prompt) = extract_antigravity_user_prompt(message) else {
                    continue;
                };
                let prompt = normalize_recent_prompt(&prompt);
                if prompt.is_empty() {
                    continue;
                }

                push_recent_entry(&mut out, pending.take());
                let timestamp = pick_first_str(message, &[&["timestamp"]])
                    .and_then(|value| timestamp_from_iso(&value))
                    .unwrap_or_else(chrono::Utc::now);
                pending = Some(RecentActivityEntry {
                    provider: ProviderId::Antigravity,
                    prompt,
                    response: None,
                    timestamp,
                    session_id: session_id.clone(),
                    terminal_label: Some(terminal_label.clone()),
                    cwd: cwd.clone(),
                    model: None,
                });
            }
            Some("antigravity") | Some("assistant") | Some("model") => {
                let Some(entry) = pending.as_mut() else {
                    continue;
                };
                if let Some(model) = pick_first_str(message, &[&["model"]]) {
                    entry.model = Some(normalize_antigravity_model(&model));
                }
                let timestamp = pick_first_str(message, &[&["timestamp"]])
                    .and_then(|value| timestamp_from_iso(&value));
                let response = extract_antigravity_assistant_text(message);
                update_recent_response(entry, response, timestamp);
            }
            _ => {}
        }
    }

    push_recent_entry(&mut out, pending);
    out
}

fn read_antigravity_chat_model_lookup(root: &Path) -> HashMap<(String, u64), String> {
    let mut out = HashMap::<(String, u64), String>::new();

    for path in discover_antigravity_chat_files(root) {
        let Ok(file) = File::open(path) else {
            continue;
        };
        let Ok(json) = serde_json::from_reader::<_, Value>(BufReader::new(file)) else {
            continue;
        };
        insert_antigravity_chat_models_from_session(&json, &mut out);
    }

    out
}

fn insert_antigravity_chat_models_from_session(
    session: &Value,
    out: &mut HashMap<(String, u64), String>,
) {
    let Some(session_id) = pick_first_str(session, &[&["sessionId"], &["id"]]) else {
        return;
    };
    let Some(messages) = session.get("messages").and_then(|value| value.as_array()) else {
        return;
    };

    let mut user_index = messages
        .iter()
        .filter(|message| message.get("type").and_then(|value| value.as_str()) == Some("user"))
        .count() as u64;
    let mut next_model: Option<String> = None;

    for message in messages.iter().rev() {
        match message.get("type").and_then(|value| value.as_str()) {
            Some("antigravity") | Some("assistant") | Some("model") => {
                if let Some(model) = pick_first_str(message, &[&["model"]]) {
                    next_model = Some(normalize_antigravity_model(&model));
                }
            }
            Some("user") => {
                user_index = user_index.saturating_sub(1);
                if let Some(model) = next_model.clone() {
                    out.insert((session_id.clone(), user_index), model);
                }
            }
            _ => {}
        }
    }
}

fn extract_codex_assistant_text(json: &Value) -> Option<String> {
    let items = json
        .get("payload")
        .and_then(|payload| payload.get("content"))
        .and_then(|value| value.as_array())?;

    let mut segments = Vec::<String>::new();
    for item in items {
        if item.get("type").and_then(|value| value.as_str()) != Some("output_text") {
            continue;
        }
        if let Some(text) = item.get("text").and_then(|value| value.as_str()) {
            let normalized = normalize_recent_prompt(text);
            if !normalized.is_empty() {
                segments.push(normalized);
            }
        }
    }

    if segments.is_empty() {
        None
    } else {
        Some(segments.join(" "))
    }
}

fn extract_codex_recent_model(json: &Value) -> Option<String> {
    pick_first_str(
        json,
        &[
            &["model"],
            &["payload", "model"],
            &["turn", "model"],
            &["payload", "info", "model"],
            &["payload", "info", "model_name"],
            &["info", "model"],
            &["info", "model_name"],
            &["message", "model"],
        ],
    )
    .map(|model| normalize_codex_model(&model))
}

fn extract_claude_message_model(json: &Value) -> Option<String> {
    pick_first_str(
        json,
        &[
            &["message", "model"],
            &["model"],
            &["message", "model_name"],
            &["payload", "model"],
        ],
    )
    .map(|model| normalize_claude_model(&model))
}

fn assistant_text_from_claude_message(json: &Value) -> Option<String> {
    let content = json
        .get("message")
        .and_then(|message| message.get("content"))?;
    if let Some(text) = content.as_str() {
        let normalized = normalize_recent_prompt(text);
        return (!normalized.is_empty()).then_some(normalized);
    }

    let items = content.as_array()?;
    let mut segments = Vec::<String>::new();
    for item in items {
        if item.get("type").and_then(|value| value.as_str()) != Some("text") {
            continue;
        }
        if let Some(text) = item.get("text").and_then(|value| value.as_str()) {
            let normalized = normalize_recent_prompt(text);
            if !normalized.is_empty() {
                segments.push(normalized);
            }
        }
    }

    if segments.is_empty() {
        None
    } else {
        Some(segments.join(" "))
    }
}

fn extract_antigravity_user_prompt(message: &Value) -> Option<String> {
    // VERIFY: Generic parsing for Antigravity
    if let Some(text) = message.get("text").and_then(|v| v.as_str()) {
        return Some(text.to_string());
    }
    if let Some(content) = message.get("content") {
        if let Some(text) = content.as_str() {
            return Some(text.to_string());
        }
        if let Some(items) = content.as_array() {
            let mut segments = Vec::<String>::new();
            for item in items {
                if let Some(text) = item.get("text").and_then(|value| value.as_str()) {
                    let normalized = normalize_recent_prompt(text);
                    if !normalized.is_empty() {
                        segments.push(normalized);
                    }
                }
            }
            if !segments.is_empty() {
                return Some(segments.join(" "));
            }
        }
    }

    None
}

fn extract_antigravity_assistant_text(message: &Value) -> Option<String> {
    // VERIFY: Generic parsing for Antigravity
    pick_first_str(message, &[&["content"], &["text"], &["message"]]).and_then(|value| {
        let normalized = normalize_recent_prompt(&value);
        (!normalized.is_empty()).then_some(normalized)
    })
}

fn update_recent_response(
    entry: &mut RecentActivityEntry,
    response: Option<String>,
    timestamp: Option<chrono::DateTime<chrono::Utc>>,
) {
    if let Some(response) = response {
        entry.response = Some(response);
    }
    if let Some(timestamp) = timestamp {
        entry.timestamp = timestamp;
    }
}

fn push_recent_entry(out: &mut Vec<RecentActivityEntry>, entry: Option<RecentActivityEntry>) {
    if let Some(entry) = entry {
        out.push(entry);
    }
}

/// Widen a session's `[first, last]` unix-seconds span with this line's
/// top-level ISO `timestamp`, if it has one.
fn note_line_timestamp(json: &Value, first: &mut Option<i64>, last: &mut Option<i64>) {
    let Some(ts) = json
        .get("timestamp")
        .and_then(|v| v.as_str())
        .and_then(timestamp_from_iso)
        .map(|t| t.timestamp())
    else {
        return;
    };
    *first = Some(first.map_or(ts, |f| f.min(ts)));
    *last = Some(last.map_or(ts, |l| l.max(ts)));
}

fn timestamp_from_iso(value: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|timestamp| timestamp.with_timezone(&chrono::Utc))
}

fn terminal_label_from_cwd(value: &str) -> Option<String> {
    Path::new(value)
        .file_name()
        .and_then(|item| item.to_str())
        .map(ToOwned::to_owned)
        .filter(|item| !item.trim().is_empty())
}

fn normalize_recent_prompt(value: &str) -> String {
    let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut trimmed = collapsed.trim().to_string();
    if trimmed.chars().count() <= 220 {
        return trimmed;
    }
    trimmed = trimmed.chars().take(217).collect::<String>();
    trimmed.push_str("...");
    trimmed
}

fn sort_and_limit_recent(
    mut entries: Vec<RecentActivityEntry>,
    limit: usize,
) -> Vec<RecentActivityEntry> {
    let mut deduped = HashMap::<String, RecentActivityEntry>::new();
    for entry in entries.drain(..) {
        let key = format!(
            "{}|{}|{}|{}",
            entry.provider.as_str(),
            entry.session_id.as_deref().unwrap_or(""),
            entry.timestamp.timestamp_millis(),
            entry.prompt
        );
        let replace = deduped
            .get(&key)
            .map(|existing| score_recent_entry(&entry) >= score_recent_entry(existing))
            .unwrap_or(true);
        if replace {
            deduped.insert(key, entry);
        }
    }

    let mut entries: Vec<RecentActivityEntry> = deduped.into_values().collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.timestamp));
    entries.truncate(limit.max(1));
    entries
}

fn score_recent_entry(entry: &RecentActivityEntry) -> usize {
    let mut score = 0;
    if entry.response.is_some() {
        score += 4;
    }
    if entry.model.is_some() {
        score += 2;
    }
    if entry.cwd.is_some() || entry.terminal_label.is_some() {
        score += 1;
    }
    score
}

impl CodexScannerCache {
    fn refresh_codex(&mut self) {
        let discovered = discover_codex_jsonl_files();
        let mut keep = HashSet::<String>::new();
        for path in discovered {
            let key = file_key(&path);
            keep.insert(key.clone());
            let meta = match std::fs::metadata(&path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            let mtime_ms = file_mtime_ms(&meta);
            let size = meta.len();
            let is_archived = path.to_string_lossy().contains("archived_sessions");

            let entry = self.files.entry(key).or_default();
            let unchanged = entry.mtime_ms == mtime_ms && entry.size == size;
            if unchanged {
                continue;
            }

            if size < entry.parsed_bytes {
                *entry = CodexFileCache::default();
            }

            entry.mtime_ms = mtime_ms;
            entry.size = size;
            entry.contribution.is_archived = is_archived;
            entry.contribution.mtime_ms = mtime_ms;

            parse_codex_file_incremental(&path, entry);
        }

        self.files.retain(|k, _| keep.contains(k));
    }

    fn codex_daily(&self) -> Vec<CodexDailyUsagePoint> {
        let mut merged = HashMap::<String, CodexDailyUsagePoint>::new();
        for item in dedupe_codex_contributions(
            self.files
                .values()
                .map(|f| f.contribution.clone())
                .collect(),
        ) {
            for (day, point) in item.daily {
                let slot = merged
                    .entry(day.clone())
                    .or_insert_with(|| CodexDailyUsagePoint {
                        day,
                        ..CodexDailyUsagePoint::default()
                    });
                slot.input_tokens = slot.input_tokens.saturating_add(point.input_tokens);
                slot.cached_input_tokens = slot
                    .cached_input_tokens
                    .saturating_add(point.cached_input_tokens);
                slot.output_tokens = slot.output_tokens.saturating_add(point.output_tokens);
                slot.total_tokens = slot.total_tokens.saturating_add(point.total_tokens);
                slot.cost_usd += point.cost_usd;
            }
        }
        let mut out: Vec<_> = merged.into_values().collect();
        out.sort_by(|a, b| a.day.cmp(&b.day));
        out
    }

    fn codex_model_daily(&self) -> Vec<CodexModelDailyUsagePoint> {
        let mut merged = HashMap::<String, CodexModelDailyUsagePoint>::new();
        for item in dedupe_codex_contributions(
            self.files
                .values()
                .map(|f| f.contribution.clone())
                .collect(),
        ) {
            for (key, point) in item.daily_by_model {
                let slot = merged
                    .entry(key)
                    .or_insert_with(|| CodexModelDailyUsagePoint {
                        day: point.day.clone(),
                        model: point.model.clone(),
                        ..CodexModelDailyUsagePoint::default()
                    });
                slot.input_tokens = slot.input_tokens.saturating_add(point.input_tokens);
                slot.cached_input_tokens = slot
                    .cached_input_tokens
                    .saturating_add(point.cached_input_tokens);
                slot.output_tokens = slot.output_tokens.saturating_add(point.output_tokens);
                slot.total_tokens = slot.total_tokens.saturating_add(point.total_tokens);
                slot.cost_usd += point.cost_usd;
            }
        }
        let mut out: Vec<_> = merged.into_values().collect();
        out.sort_by(|a, b| a.day.cmp(&b.day).then(a.model.cmp(&b.model)));
        out
    }
}

impl ClaudeScannerCache {
    fn refresh_claude(&mut self) {
        let roots = resolve_claude_project_roots();
        let mut files = Vec::<PathBuf>::new();
        for root in roots {
            collect_jsonl_recursive(&root, &mut files);
        }

        let mut keep = HashSet::<String>::new();
        for path in files {
            let key = file_key(&path);
            keep.insert(key.clone());
            let meta = match std::fs::metadata(&path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            let mtime_ms = file_mtime_ms(&meta);
            let size = meta.len();

            let entry = self.files.entry(key).or_default();
            let unchanged = entry.mtime_ms == mtime_ms && entry.size == size;
            if unchanged {
                continue;
            }

            if size < entry.parsed_bytes {
                *entry = ClaudeFileCache::default();
            }

            entry.mtime_ms = mtime_ms;
            entry.size = size;
            parse_claude_file_incremental(&path, entry);
        }

        self.files.retain(|k, _| keep.contains(k));
    }

    /// Messages that appear in more than one transcript (resumed / continued
    /// sessions copy prior turns into the new .jsonl). Per-file dedupe can't
    /// see these, so the aggregators subtract every copy after the first.
    /// Files are visited in sorted order so the kept copy is stable.
    fn cross_file_duplicates(&self) -> Vec<&ClaudeStreamEntry> {
        let mut keys: Vec<&String> = self.files.keys().collect();
        keys.sort();
        let mut seen = HashSet::<&str>::new();
        let mut dups = Vec::new();
        for key in keys {
            for (id, entry) in &self.files[key].seen_stream_ids {
                if !seen.insert(id.as_str()) {
                    dups.push(entry);
                }
            }
        }
        dups
    }

    fn claude_snapshot(&self) -> ClaudeCostSnapshot {
        let mut snap = ClaudeCostSnapshot {
            source: "cli-derived".to_string(),
            last_scan_at: epoch_ms_now(),
            ..ClaudeCostSnapshot::default()
        };
        for file in self.files.values() {
            let c = &file.contribution;
            snap.input_tokens = snap.input_tokens.saturating_add(c.input);
            snap.cache_read_input_tokens = snap
                .cache_read_input_tokens
                .saturating_add(c.cache_read_input);
            snap.cache_creation_input_tokens = snap
                .cache_creation_input_tokens
                .saturating_add(c.cache_creation_input);
            snap.output_tokens = snap.output_tokens.saturating_add(c.output);
            snap.total_tokens = snap.total_tokens.saturating_add(c.total);
            snap.total_cost_usd += c.cost;
            snap.deduped_chunks = snap.deduped_chunks.saturating_add(c.deduped_chunks);
        }
        for d in self.cross_file_duplicates() {
            snap.input_tokens = snap.input_tokens.saturating_sub(d.input);
            snap.cache_read_input_tokens =
                snap.cache_read_input_tokens.saturating_sub(d.cache_read);
            snap.cache_creation_input_tokens = snap
                .cache_creation_input_tokens
                .saturating_sub(d.cache_create);
            snap.output_tokens = snap.output_tokens.saturating_sub(d.output);
            snap.total_tokens = snap.total_tokens.saturating_sub(stream_entry_total(d));
            snap.total_cost_usd = (snap.total_cost_usd - d.cost).max(0.0);
            snap.deduped_chunks = snap.deduped_chunks.saturating_add(1);
        }
        snap.files_scanned = self.files.len() as u64;
        snap
    }

    fn claude_daily(&self) -> Vec<ClaudeDailyUsagePoint> {
        let mut merged = HashMap::<String, ClaudeDailyUsagePoint>::new();
        for file in self.files.values() {
            for (day, point) in &file.contribution.daily {
                let slot = merged
                    .entry(day.clone())
                    .or_insert_with(|| ClaudeDailyUsagePoint {
                        day: day.clone(),
                        ..ClaudeDailyUsagePoint::default()
                    });
                slot.input_tokens = slot.input_tokens.saturating_add(point.input_tokens);
                slot.cache_read_input_tokens = slot
                    .cache_read_input_tokens
                    .saturating_add(point.cache_read_input_tokens);
                slot.cache_creation_input_tokens = slot
                    .cache_creation_input_tokens
                    .saturating_add(point.cache_creation_input_tokens);
                slot.output_tokens = slot.output_tokens.saturating_add(point.output_tokens);
                slot.total_tokens = slot.total_tokens.saturating_add(point.total_tokens);
                slot.cost_usd += point.cost_usd;
            }
        }
        for d in self.cross_file_duplicates() {
            if let Some(slot) = merged.get_mut(&d.day) {
                slot.input_tokens = slot.input_tokens.saturating_sub(d.input);
                slot.cache_read_input_tokens =
                    slot.cache_read_input_tokens.saturating_sub(d.cache_read);
                slot.cache_creation_input_tokens = slot
                    .cache_creation_input_tokens
                    .saturating_sub(d.cache_create);
                slot.output_tokens = slot.output_tokens.saturating_sub(d.output);
                slot.total_tokens = slot.total_tokens.saturating_sub(stream_entry_total(d));
                slot.cost_usd = (slot.cost_usd - d.cost).max(0.0);
            }
        }
        let mut out: Vec<_> = merged.into_values().collect();
        out.sort_by(|a, b| a.day.cmp(&b.day));
        out
    }

    fn claude_model_daily(&self) -> Vec<ClaudeModelDailyUsagePoint> {
        let mut merged = HashMap::<String, ClaudeModelDailyUsagePoint>::new();
        for file in self.files.values() {
            for (key, point) in &file.contribution.daily_by_model {
                let slot =
                    merged
                        .entry(key.clone())
                        .or_insert_with(|| ClaudeModelDailyUsagePoint {
                            day: point.day.clone(),
                            model: point.model.clone(),
                            ..ClaudeModelDailyUsagePoint::default()
                        });
                slot.input_tokens = slot.input_tokens.saturating_add(point.input_tokens);
                slot.cache_read_input_tokens = slot
                    .cache_read_input_tokens
                    .saturating_add(point.cache_read_input_tokens);
                slot.cache_creation_input_tokens = slot
                    .cache_creation_input_tokens
                    .saturating_add(point.cache_creation_input_tokens);
                slot.cache_creation_1h_input_tokens = slot
                    .cache_creation_1h_input_tokens
                    .saturating_add(point.cache_creation_1h_input_tokens);
                slot.output_tokens = slot.output_tokens.saturating_add(point.output_tokens);
                slot.total_tokens = slot.total_tokens.saturating_add(point.total_tokens);
                slot.cost_usd += point.cost_usd;
            }
        }
        for d in self.cross_file_duplicates() {
            if let Some(slot) = merged.get_mut(&format!("{}|{}", d.day, d.model)) {
                slot.input_tokens = slot.input_tokens.saturating_sub(d.input);
                slot.cache_read_input_tokens =
                    slot.cache_read_input_tokens.saturating_sub(d.cache_read);
                slot.cache_creation_input_tokens = slot
                    .cache_creation_input_tokens
                    .saturating_sub(d.cache_create);
                slot.cache_creation_1h_input_tokens = slot
                    .cache_creation_1h_input_tokens
                    .saturating_sub(d.cache_create_1h);
                slot.output_tokens = slot.output_tokens.saturating_sub(d.output);
                slot.total_tokens = slot.total_tokens.saturating_sub(stream_entry_total(d));
                slot.cost_usd = (slot.cost_usd - d.cost).max(0.0);
            }
        }
        let mut out: Vec<_> = merged.into_values().collect();
        out.sort_by(|a, b| a.day.cmp(&b.day).then(a.model.cmp(&b.model)));
        out
    }
}

/// Token total a single Claude message contributed (matches the per-line
/// `total`: cache reads are not counted toward it).
fn stream_entry_total(e: &ClaudeStreamEntry) -> u64 {
    e.input
        .saturating_add(e.cache_create)
        .saturating_add(e.output)
}

impl AntigravityScannerCache {
    fn refresh_antigravity(&mut self) {
        let mut files = Vec::<PathBuf>::new();
        for log_file in discover_antigravity_log_files() {
            if let Some(root) = log_file.path.parent() {
                files.extend(discover_antigravity_chat_files(root));
            }
        }

        let mut keep = HashSet::<String>::new();
        for path in files {
            let key = file_key(&path);
            keep.insert(key.clone());
            let meta = match std::fs::metadata(&path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            let mtime_ms = file_mtime_ms(&meta);
            let size = meta.len();

            let entry = self.files.entry(key).or_default();
            let unchanged = entry.mtime_ms == mtime_ms && entry.size == size;
            if unchanged {
                continue;
            }

            if size < entry.parsed_bytes {
                *entry = AntigravityFileCache::default();
            }

            entry.mtime_ms = mtime_ms;
            entry.size = size;
            parse_antigravity_file_incremental(&path, entry);
        }

        self.files.retain(|k, _| keep.contains(k));
    }

    #[allow(dead_code)] // Supports local token analytics, never subscription quota estimates.
    fn antigravity_daily(&self) -> Vec<AntigravityDailyUsagePoint> {
        let mut merged = HashMap::<String, AntigravityDailyUsagePoint>::new();
        for file in self.files.values() {
            for (day, point) in &file.contribution.daily {
                let slot =
                    merged
                        .entry(day.clone())
                        .or_insert_with(|| AntigravityDailyUsagePoint {
                            day: day.clone(),
                            ..AntigravityDailyUsagePoint::default()
                        });
                slot.input_tokens = slot.input_tokens.saturating_add(point.input_tokens);
                slot.cache_read_tokens = slot
                    .cache_read_tokens
                    .saturating_add(point.cache_read_tokens);
                slot.output_tokens = slot.output_tokens.saturating_add(point.output_tokens);
                slot.total_tokens = slot.total_tokens.saturating_add(point.total_tokens);
                slot.cost_usd += point.cost_usd;
            }
        }
        let mut out: Vec<_> = merged.into_values().collect();
        out.sort_by(|a, b| a.day.cmp(&b.day));
        out
    }

    fn antigravity_model_daily(&self) -> Vec<AntigravityModelDailyUsagePoint> {
        let mut merged = HashMap::<String, AntigravityModelDailyUsagePoint>::new();
        for file in self.files.values() {
            for (key, point) in &file.contribution.daily_by_model {
                let slot =
                    merged
                        .entry(key.clone())
                        .or_insert_with(|| AntigravityModelDailyUsagePoint {
                            day: point.day.clone(),
                            model: point.model.clone(),
                            ..AntigravityModelDailyUsagePoint::default()
                        });
                slot.input_tokens = slot.input_tokens.saturating_add(point.input_tokens);
                slot.cache_read_tokens = slot
                    .cache_read_tokens
                    .saturating_add(point.cache_read_tokens);
                slot.output_tokens = slot.output_tokens.saturating_add(point.output_tokens);
                slot.total_tokens = slot.total_tokens.saturating_add(point.total_tokens);
                slot.cost_usd += point.cost_usd;
            }
        }
        let mut out: Vec<_> = merged.into_values().collect();
        out.sort_by(|a, b| a.day.cmp(&b.day).then(a.model.cmp(&b.model)));
        out
    }
}

/// Length of the prefix of `buf` made of complete JSONL lines. A trailing
/// fragment after the last newline is included only if it is already a
/// complete JSON value (a final line written without a newline).
fn complete_jsonl_len(buf: &[u8]) -> usize {
    let end = buf.iter().rposition(|&b| b == b'\n').map_or(0, |p| p + 1);
    let tail = &buf[end..];
    if !tail.is_empty() && serde_json::from_slice::<serde::de::IgnoredAny>(tail).is_ok() {
        buf.len()
    } else {
        end
    }
}

fn parse_codex_file_incremental(path: &Path, cache: &mut CodexFileCache) {
    let Ok(mut file) = File::open(path) else {
        return;
    };
    if file.seek(SeekFrom::Start(cache.parsed_bytes)).is_err() {
        return;
    }
    let mut buf = Vec::<u8>::new();
    if file.read_to_end(&mut buf).is_err() {
        return;
    }
    // Only consume complete lines: a line the CLI is still appending must be
    // re-read whole next time, not skipped half-parsed.
    let consumed = complete_jsonl_len(&buf);
    buf.truncate(consumed);
    cache.parsed_bytes = cache.parsed_bytes.saturating_add(consumed as u64);

    let reader = BufReader::new(buf.as_slice());
    for line in reader.lines().map_while(Result::ok) {
        let Ok(json) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let entry_type = json.get("type").and_then(|v| v.as_str()).unwrap_or("");
        note_line_timestamp(
            &json,
            &mut cache.contribution.first_ts,
            &mut cache.contribution.last_ts,
        );
        if matches!(entry_type, "session_meta" | "turn_context") {
            if let Some(cwd) = pick_first_str(&json, &[&["cwd"], &["payload", "cwd"]]) {
                cache.contribution.cwd = Some(cwd);
            }
        }
        match entry_type {
            "session_meta" => {
                if let Some(sid) = pick_first_str(
                    &json,
                    &[&["session_id"], &["session", "id"], &["payload", "id"]],
                ) {
                    cache.session_id = Some(sid.clone());
                    cache.contribution.session_id = Some(sid);
                }
            }
            "turn_context" => {
                if let Some(model) = pick_first_str(
                    &json,
                    &[&["model"], &["payload", "model"], &["turn", "model"]],
                ) {
                    cache.last_model = Some(normalize_codex_model(&model));
                    cache.contribution.model_hint = cache.last_model.clone();
                }
            }
            "event_msg" => {
                let payload_type =
                    pick_first_str(&json, &[&["payload", "type"], &["payload_type"]])
                        .unwrap_or_default();
                if payload_type != "token_count" {
                    continue;
                }
                let info = json
                    .get("payload")
                    .and_then(|p| p.get("info"))
                    .or_else(|| json.get("info"));
                let Some(info) = info else {
                    continue;
                };

                let model =
                    pick_first_str(info, &[&["model"], &["model_name"], &["metadata", "model"]])
                        .or_else(|| cache.last_model.clone())
                        .unwrap_or_default();
                let model_norm = normalize_codex_model(&model);

                let mut delta_input = 0u64;
                let mut delta_cached = 0u64;
                let mut delta_output = 0u64;

                if let Some(total) = info.get("total_token_usage") {
                    let total_input =
                        pick_first_u64(total, &[&["input_tokens"], &["prompt_tokens"], &["input"]])
                            .unwrap_or(0);
                    let total_cached = pick_first_u64(
                        total,
                        &[&["cached_input_tokens"], &["cache_read_input_tokens"]],
                    )
                    .unwrap_or(0)
                    .min(total_input);
                    let total_output = pick_first_u64(
                        total,
                        &[&["output_tokens"], &["completion_tokens"], &["output"]],
                    )
                    .unwrap_or(0);

                    delta_input = total_input.saturating_sub(cache.last_totals.input);
                    delta_cached = total_cached.saturating_sub(cache.last_totals.cached_input);
                    delta_output = total_output.saturating_sub(cache.last_totals.output);

                    cache.last_totals.input = total_input;
                    cache.last_totals.cached_input = total_cached;
                    cache.last_totals.output = total_output;
                } else if let Some(last) = info.get("last_token_usage") {
                    delta_input =
                        pick_first_u64(last, &[&["input_tokens"], &["prompt_tokens"]]).unwrap_or(0);
                    delta_cached = pick_first_u64(
                        last,
                        &[&["cached_input_tokens"], &["cache_read_input_tokens"]],
                    )
                    .unwrap_or(0)
                    .min(delta_input);
                    delta_output =
                        pick_first_u64(last, &[&["output_tokens"], &["completion_tokens"]])
                            .unwrap_or(0);
                }

                if delta_input == 0 && delta_output == 0 {
                    continue;
                }

                let delta_total = delta_input.saturating_add(delta_output);
                let delta_cost =
                    codex_cost_usd(&model_norm, delta_input, delta_cached, delta_output);
                cache.contribution.input = cache.contribution.input.saturating_add(delta_input);
                cache.contribution.cached_input =
                    cache.contribution.cached_input.saturating_add(delta_cached);
                cache.contribution.output = cache.contribution.output.saturating_add(delta_output);
                cache.contribution.total = cache.contribution.total.saturating_add(delta_total);
                cache.contribution.cost += delta_cost;
                cache.contribution.model_hint = Some(model_norm.clone());
                if cache.contribution.session_id.is_none() {
                    cache.contribution.session_id = cache.session_id.clone();
                }

                let day = day_from_json_or_now(&json);
                let daily = cache
                    .contribution
                    .daily
                    .entry(day.clone())
                    .or_insert_with(|| CodexDailyUsagePoint {
                        day: day.clone(),
                        ..CodexDailyUsagePoint::default()
                    });
                daily.input_tokens = daily.input_tokens.saturating_add(delta_input);
                daily.cached_input_tokens = daily.cached_input_tokens.saturating_add(delta_cached);
                daily.output_tokens = daily.output_tokens.saturating_add(delta_output);
                daily.total_tokens = daily.total_tokens.saturating_add(delta_total);
                daily.cost_usd += delta_cost;

                let model_key = format!("{day}|{model_norm}");
                let model_daily = cache
                    .contribution
                    .daily_by_model
                    .entry(model_key)
                    .or_insert_with(|| CodexModelDailyUsagePoint {
                        day: day.clone(),
                        model: model_norm.clone(),
                        ..CodexModelDailyUsagePoint::default()
                    });
                model_daily.input_tokens = model_daily.input_tokens.saturating_add(delta_input);
                model_daily.cached_input_tokens =
                    model_daily.cached_input_tokens.saturating_add(delta_cached);
                model_daily.output_tokens = model_daily.output_tokens.saturating_add(delta_output);
                model_daily.total_tokens = model_daily.total_tokens.saturating_add(delta_total);
                model_daily.cost_usd += delta_cost;
            }
            _ => {}
        }
    }
}

fn parse_claude_file_incremental(path: &Path, cache: &mut ClaudeFileCache) {
    let Ok(mut file) = File::open(path) else {
        return;
    };
    if file.seek(SeekFrom::Start(cache.parsed_bytes)).is_err() {
        return;
    }
    let mut buf = Vec::<u8>::new();
    if file.read_to_end(&mut buf).is_err() {
        return;
    }
    // Only consume complete lines: a line the CLI is still appending must be
    // re-read whole next time, not skipped half-parsed.
    let consumed = complete_jsonl_len(&buf);
    buf.truncate(consumed);
    cache.parsed_bytes = cache.parsed_bytes.saturating_add(consumed as u64);

    let reader = BufReader::new(buf.as_slice());
    for line in reader.lines().map_while(Result::ok) {
        let Ok(json) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        note_line_timestamp(
            &json,
            &mut cache.contribution.first_ts,
            &mut cache.contribution.last_ts,
        );
        if let Some(sid) = pick_first_str(&json, &[&["sessionId"], &["session_id"]]) {
            cache.contribution.session_id = Some(sid);
        }
        if let Some(cwd) = pick_first_str(&json, &[&["cwd"]]) {
            cache.contribution.cwd = Some(cwd);
        }
        if json.get("type").and_then(|v| v.as_str()) != Some("assistant") {
            continue;
        }
        let Some(usage) = json.get("message").and_then(|m| m.get("usage")) else {
            continue;
        };

        let input = pick_first_u64(usage, &[&["input_tokens"]]).unwrap_or(0);
        let cache_read = pick_first_u64(usage, &[&["cache_read_input_tokens"]]).unwrap_or(0);
        let cache_create = pick_first_u64(usage, &[&["cache_creation_input_tokens"]]).unwrap_or(0);
        let cache_create_1h =
            pick_first_u64(usage, &[&["cache_creation", "ephemeral_1h_input_tokens"]])
                .unwrap_or(0)
                .min(cache_create);
        let output = pick_first_u64(usage, &[&["output_tokens"]]).unwrap_or(0);
        if input == 0 && cache_read == 0 && cache_create == 0 && output == 0 {
            continue;
        }

        let model = pick_first_str(
            &json,
            &[
                &["message", "model"],
                &["model"],
                &["message", "model_name"],
            ],
        )
        .unwrap_or_default();
        let model_norm = normalize_claude_model(&model);
        let cost = claude_cost_usd(&model_norm, input, cache_read, cache_create, output)
            + claude_1h_write_surcharge_usd(&model_norm, cache_create_1h);
        let total = input.saturating_add(cache_create).saturating_add(output);
        let day = day_from_json_or_now(&json);

        // Claude Code logs multiple streaming chunks per message, each with the same
        // message_id:request_id. Later chunks carry the final (larger) output_tokens.
        // When we see a duplicate key, subtract the old values and add the new ones
        // so we always reflect the latest (most complete) token counts.
        let message_id =
            pick_first_str(&json, &[&["message", "id"], &["message_id"]]).unwrap_or_default();
        let request_id = pick_first_str(
            &json,
            &[&["requestId"], &["request_id"], &["request", "id"]],
        )
        .unwrap_or_default();
        // Lines without a requestId still dedupe on message.id alone so their
        // streaming chunks are not each added in full.
        if !message_id.is_empty() {
            let dedupe_key = if request_id.is_empty() {
                message_id.clone()
            } else {
                format!("{message_id}:{request_id}")
            };
            if let Some(prev) = cache.seen_stream_ids.get(&dedupe_key) {
                // Subtract previous chunk's contribution before adding the new one
                cache.contribution.deduped_chunks =
                    cache.contribution.deduped_chunks.saturating_add(1);
                let prev_total = prev
                    .input
                    .saturating_add(prev.cache_create)
                    .saturating_add(prev.output);
                cache.contribution.input = cache.contribution.input.saturating_sub(prev.input);
                cache.contribution.cache_read_input = cache
                    .contribution
                    .cache_read_input
                    .saturating_sub(prev.cache_read);
                cache.contribution.cache_creation_input = cache
                    .contribution
                    .cache_creation_input
                    .saturating_sub(prev.cache_create);
                cache.contribution.output = cache.contribution.output.saturating_sub(prev.output);
                cache.contribution.total = cache.contribution.total.saturating_sub(prev_total);
                cache.contribution.cost -= prev.cost;

                if let Some(daily) = cache.contribution.daily.get_mut(&prev.day) {
                    daily.input_tokens = daily.input_tokens.saturating_sub(prev.input);
                    daily.cache_read_input_tokens = daily
                        .cache_read_input_tokens
                        .saturating_sub(prev.cache_read);
                    daily.cache_creation_input_tokens = daily
                        .cache_creation_input_tokens
                        .saturating_sub(prev.cache_create);
                    daily.output_tokens = daily.output_tokens.saturating_sub(prev.output);
                    daily.total_tokens = daily.total_tokens.saturating_sub(prev_total);
                    daily.cost_usd -= prev.cost;
                }

                let prev_model_key = format!("{}|{}", prev.day, prev.model);
                if let Some(md) = cache.contribution.daily_by_model.get_mut(&prev_model_key) {
                    md.input_tokens = md.input_tokens.saturating_sub(prev.input);
                    md.cache_read_input_tokens =
                        md.cache_read_input_tokens.saturating_sub(prev.cache_read);
                    md.cache_creation_input_tokens = md
                        .cache_creation_input_tokens
                        .saturating_sub(prev.cache_create);
                    md.cache_creation_1h_input_tokens = md
                        .cache_creation_1h_input_tokens
                        .saturating_sub(prev.cache_create_1h);
                    md.output_tokens = md.output_tokens.saturating_sub(prev.output);
                    md.total_tokens = md.total_tokens.saturating_sub(prev_total);
                    md.cost_usd -= prev.cost;
                }
            }
            cache.seen_stream_ids.insert(
                dedupe_key,
                ClaudeStreamEntry {
                    input,
                    cache_read,
                    cache_create,
                    cache_create_1h,
                    output,
                    cost,
                    day: day.clone(),
                    model: model_norm.clone(),
                },
            );
        }

        cache.contribution.input = cache.contribution.input.saturating_add(input);
        cache.contribution.cache_read_input = cache
            .contribution
            .cache_read_input
            .saturating_add(cache_read);
        cache.contribution.cache_creation_input = cache
            .contribution
            .cache_creation_input
            .saturating_add(cache_create);
        cache.contribution.output = cache.contribution.output.saturating_add(output);
        cache.contribution.total = cache.contribution.total.saturating_add(total);
        cache.contribution.cost += cost;

        let daily = cache
            .contribution
            .daily
            .entry(day.clone())
            .or_insert_with(|| ClaudeDailyUsagePoint {
                day: day.clone(),
                ..ClaudeDailyUsagePoint::default()
            });
        daily.input_tokens = daily.input_tokens.saturating_add(input);
        daily.cache_read_input_tokens = daily.cache_read_input_tokens.saturating_add(cache_read);
        daily.cache_creation_input_tokens = daily
            .cache_creation_input_tokens
            .saturating_add(cache_create);
        daily.output_tokens = daily.output_tokens.saturating_add(output);
        daily.total_tokens = daily.total_tokens.saturating_add(total);
        daily.cost_usd += cost;

        let model_key = format!("{day}|{model_norm}");
        let model_daily = cache
            .contribution
            .daily_by_model
            .entry(model_key)
            .or_insert_with(|| ClaudeModelDailyUsagePoint {
                day: day.clone(),
                model: model_norm.clone(),
                ..ClaudeModelDailyUsagePoint::default()
            });
        model_daily.input_tokens = model_daily.input_tokens.saturating_add(input);
        model_daily.cache_read_input_tokens = model_daily
            .cache_read_input_tokens
            .saturating_add(cache_read);
        model_daily.cache_creation_input_tokens = model_daily
            .cache_creation_input_tokens
            .saturating_add(cache_create);
        model_daily.cache_creation_1h_input_tokens = model_daily
            .cache_creation_1h_input_tokens
            .saturating_add(cache_create_1h);
        model_daily.output_tokens = model_daily.output_tokens.saturating_add(output);
        model_daily.total_tokens = model_daily.total_tokens.saturating_add(total);
        model_daily.cost_usd += cost;
    }
}
// Cost computation moved to `crate::pricing`. The wrapper kept here so the
// existing call-sites stay simple — see `pricing.rs` for the rate tables.
use crate::pricing::antigravity_cost_usd;

fn parse_antigravity_file_incremental(path: &Path, cache: &mut AntigravityFileCache) {
    let Ok(content) = std::fs::read_to_string(path) else {
        return;
    };

    let mut contribution = AntigravityContribution::default();
    let mut first_day: Option<String> = None;

    // Try parsing as a single JSON object first (legacy format)
    if let Ok(json) = serde_json::from_str::<Value>(&content) {
        first_day = pick_first_str(&json, &[&["startTime"], &["timestamp"], &["created_at"]])
            .and_then(|s| try_iso_to_day(&s));

        if let Some(messages) = json.get("messages").and_then(|v| v.as_array()) {
            for msg in messages {
                process_antigravity_message(msg, &mut contribution, &first_day);
            }
        }
    } else {
        // Fallback to line-by-line (new JSONL format)
        for line in content.lines() {
            let Ok(json) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if first_day.is_none() {
                first_day =
                    pick_first_str(&json, &[&["startTime"], &["timestamp"], &["created_at"]])
                        .and_then(|s| try_iso_to_day(&s));
            }

            if let Some(set) = json.get("$set") {
                if let Some(messages) = set.get("messages").and_then(|v| v.as_array()) {
                    for msg in messages {
                        process_antigravity_message(msg, &mut contribution, &first_day);
                    }
                }
            }
            if json.get("tokens").is_some() || json.get("usage").is_some() {
                process_antigravity_message(&json, &mut contribution, &first_day);
            }
        }
    }

    cache.contribution = contribution;
}

fn process_antigravity_message(
    msg: &Value,
    contribution: &mut AntigravityContribution,
    fallback_day: &Option<String>,
) {
    // VERIFY: Generic parsing for Antigravity tokens/usage
    let usage = msg.get("tokens").or_else(|| msg.get("usage"));
    if let Some(tokens) = usage {
        let input = pick_first_u64(tokens, &[&["input"], &["prompt_tokens"], &["input_tokens"]])
            .unwrap_or(0);
        let output = pick_first_u64(
            tokens,
            &[&["output"], &["completion_tokens"], &["output_tokens"]],
        )
        .unwrap_or(0);
        let cached = pick_first_u64(
            tokens,
            &[
                &["cached"],
                &["cache_read_tokens"],
                &["cache_read_input_tokens"],
            ],
        )
        .unwrap_or(0);
        let total =
            pick_first_u64(tokens, &[&["total"], &["total_tokens"]]).unwrap_or(input + output);

        let model = msg
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or("antigravity-mixed");
        let model_norm = normalize_antigravity_model(model);

        let day = pick_first_str(msg, &[&["timestamp"], &["startTime"], &["created_at"]])
            .and_then(|s| try_iso_to_day(&s))
            .or_else(|| fallback_day.clone())
            .unwrap_or_else(|| day_from_ms(epoch_ms_now()));

        let cost = antigravity_cost_usd(&model_norm, &day, input, cached, output);

        contribution.input = contribution.input.saturating_add(input);
        contribution.cache_read = contribution.cache_read.saturating_add(cached);
        contribution.output = contribution.output.saturating_add(output);
        contribution.total = contribution.total.saturating_add(total);
        contribution.cost += cost;

        let daily =
            contribution
                .daily
                .entry(day.clone())
                .or_insert_with(|| AntigravityDailyUsagePoint {
                    day: day.clone(),
                    ..AntigravityDailyUsagePoint::default()
                });
        daily.input_tokens = daily.input_tokens.saturating_add(input);
        daily.cache_read_tokens = daily.cache_read_tokens.saturating_add(cached);
        daily.output_tokens = daily.output_tokens.saturating_add(output);
        daily.total_tokens = daily.total_tokens.saturating_add(total);
        daily.cost_usd += cost;

        let model_key = format!("{day}|{model_norm}");
        let model_daily = contribution
            .daily_by_model
            .entry(model_key)
            .or_insert_with(|| AntigravityModelDailyUsagePoint {
                day: day.clone(),
                model: model_norm.clone(),
                ..AntigravityModelDailyUsagePoint::default()
            });
        model_daily.input_tokens = model_daily.input_tokens.saturating_add(input);
        model_daily.cache_read_tokens = model_daily.cache_read_tokens.saturating_add(cached);
        model_daily.output_tokens = model_daily.output_tokens.saturating_add(output);
        model_daily.total_tokens = model_daily.total_tokens.saturating_add(total);
        model_daily.cost_usd += cost;
    }
}

fn dedupe_codex_contributions(items: Vec<CodexContribution>) -> Vec<CodexContribution> {
    let mut by_session = HashMap::<String, CodexContribution>::new();
    let mut no_session = Vec::<CodexContribution>::new();

    for item in items {
        if let Some(sid) = &item.session_id {
            let keep = match by_session.get(sid) {
                Some(existing) => should_replace_codex(existing, &item),
                None => true,
            };
            if keep {
                by_session.insert(sid.clone(), item);
            }
        } else {
            no_session.push(item);
        }
    }

    let mut out: Vec<CodexContribution> = by_session.into_values().collect();
    out.extend(no_session);
    out
}

fn resolve_claude_config_roots() -> Vec<PathBuf> {
    let mut roots = Vec::<PathBuf>::new();
    if let Ok(config_roots) = std::env::var("CLAUDE_CONFIG_DIR") {
        for part in config_roots.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            roots.push(PathBuf::from(trimmed));
        }
    }
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join(".config").join("claude"));
        roots.push(home.join(".claude"));
    }
    roots
}

fn should_replace_codex(existing: &CodexContribution, next: &CodexContribution) -> bool {
    if existing.is_archived != next.is_archived {
        return existing.is_archived && !next.is_archived;
    }
    next.mtime_ms >= existing.mtime_ms
}

fn discover_codex_jsonl_files() -> Vec<PathBuf> {
    let mut roots = Vec::<PathBuf>::new();
    if let Ok(custom) = std::env::var("CODEX_HOME") {
        if !custom.trim().is_empty() {
            roots.push(PathBuf::from(custom));
        }
    }
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join(".codex"));
    }

    let mut out = Vec::<PathBuf>::new();
    for root in roots {
        collect_jsonl_recursive(&root.join("sessions"), &mut out);
        collect_jsonl_recursive(&root.join("archived_sessions"), &mut out);
    }
    out
}

fn resolve_claude_project_roots() -> Vec<PathBuf> {
    resolve_claude_config_roots()
        .into_iter()
        .map(|root| root.join("projects"))
        .collect()
}

fn collect_jsonl_recursive(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            collect_jsonl_recursive(&path, out);
            continue;
        }
        let is_jsonl = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("jsonl"))
            .unwrap_or(false);
        if is_jsonl {
            out.push(path);
        }
    }
}

// Cost computations moved to `crate::pricing` so all rate tables live in one
// place. The thin wrappers below preserve the existing call signatures used
// by the scanners above.
use crate::pricing::{claude_1h_write_surcharge_usd, claude_cost_usd, codex_cost_usd};

/// Normalize an OpenAI/Codex model id.
///
/// Only the vendor prefix is stripped; the version is deliberately preserved so
/// `pricing::codex_rates` can tell `gpt-5-mini` from `gpt-5`. The previous
/// implementation collapsed anything matching `openai/gpt-5` down to `gpt-5`
/// *before* testing the `-mini` / `-nano` suffixes, which billed
/// `openai/gpt-5-nano` at 25× its real rate.
fn normalize_codex_model(model: &str) -> String {
    let raw = model.trim().to_ascii_lowercase();
    strip_vendor_prefix(&raw).to_string()
}

/// Normalize a Claude model id to a stable, **version-preserving** key.
///
/// Strips the vendor prefix and the trailing `-YYYYMMDD` snapshot date so
/// `anthropic/claude-sonnet-4-5-20250929` and `claude-sonnet-4-5` collapse onto
/// one key. The version digits survive because cost is computed from this
/// normalized name (see `claude_cost_usd` call below) and `pricing::claude_rates`
/// prices Opus 4.1 ($15/$75) very differently from Opus 4.5+ ($5/$25).
fn normalize_claude_model(model: &str) -> String {
    let raw = model.trim().to_ascii_lowercase();
    strip_date_suffix(strip_vendor_prefix(&raw)).to_string()
}

fn normalize_antigravity_model(model: &str) -> String {
    let raw = model.trim().to_ascii_lowercase();
    // Map legacy branding to new provider name
    strip_vendor_prefix(&raw).replace(&format!("{}mini", "ge"), "antigravity")
}

/// Drop a `vendor/` prefix (`openai/gpt-5-mini` → `gpt-5-mini`).
fn strip_vendor_prefix(model: &str) -> &str {
    model.rsplit('/').next().unwrap_or(model)
}

/// Drop a trailing `-YYYYMMDD` snapshot suffix, if present.
fn strip_date_suffix(model: &str) -> &str {
    match model.rsplit_once('-') {
        Some((head, tail)) if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_digit()) => head,
        _ => model,
    }
}

fn pick_first_str(value: &Value, candidates: &[&[&str]]) -> Option<String> {
    for path in candidates {
        if let Some(v) = get_at_path(value, path).and_then(|v| v.as_str()) {
            if !v.trim().is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn pick_first_u64(value: &Value, candidates: &[&[&str]]) -> Option<u64> {
    for path in candidates {
        if let Some(v) = get_at_path(value, path) {
            if let Some(n) = v.as_u64() {
                return Some(n);
            }
            if let Some(s) = v.as_str() {
                if let Ok(n) = s.parse::<u64>() {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn pick_first_array_strings(value: &Value, candidates: &[&[&str]]) -> Vec<String> {
    for path in candidates {
        if let Some(arr) = get_at_path(value, path).and_then(|v| v.as_array()) {
            return arr
                .iter()
                .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                .filter(|s| !s.trim().is_empty())
                .collect();
        }
    }
    Vec::new()
}

fn get_at_path<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    Some(current)
}

fn day_from_json_or_now(json: &Value) -> String {
    // First try numeric timestamps
    if let Some(ts) = pick_first_u64(
        json,
        &[
            &["timestamp"],
            &["ts"],
            &["created_at"],
            &["message", "created_at"],
        ],
    ) {
        return if ts > 10_000_000_000 {
            day_from_ms(ts)
        } else {
            day_from_ms(ts.saturating_mul(1000))
        };
    }

    // Then try ISO 8601 / RFC 3339 string timestamps (e.g. "2026-01-16T18:10:57.334Z")
    for path in &[
        &["timestamp"][..],
        &["ts"],
        &["created_at"],
        &["message", "created_at"],
    ] {
        if let Some(s) = get_at_path(json, path).and_then(|v| v.as_str()) {
            if let Some(day) = try_iso_to_day(s) {
                return day;
            }
        }
    }

    // Fallback to current time
    day_from_ms(epoch_ms_now())
}

/// Extract "YYYY-MM-DD" from an ISO 8601 / RFC 3339 string like "2026-01-16T18:10:57.334Z".
fn try_iso_to_day(s: &str) -> Option<String> {
    // Expect at least "YYYY-MM-DD" (10 chars) with dashes at positions 4 and 7
    if s.len() >= 10 && s.as_bytes()[4] == b'-' && s.as_bytes()[7] == b'-' {
        let date_part = s.get(..10)?;
        // Basic validation: all other chars should be digits
        let valid = date_part.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        });
        if valid {
            return Some(date_part.to_string());
        }
    }
    None
}

fn day_from_ms(ms: u64) -> String {
    let total_days = (ms / 1000) / 86_400;
    ymd_from_days(total_days)
}

fn ymd_from_days(mut days: u64) -> String {
    let mut year = 1970u64;
    loop {
        let dy = if is_leap(year) { 366 } else { 365 };
        if days < dy {
            break;
        }
        days -= dy;
        year += 1;
    }
    let months = [
        31u64,
        if is_leap(year) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let mut month = 1u64;
    for dm in months {
        if days < dm {
            break;
        }
        days -= dm;
        month += 1;
    }
    let day = days + 1;
    format!("{year:04}-{month:02}-{day:02}")
}

fn is_leap(year: u64) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

fn file_key(path: &Path) -> String {
    path.to_string_lossy().to_string()
}

fn file_mtime_ms(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn epoch_ms_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
#[cfg(test)]
// `write_literal` fires on the `writeln!(f, "{}", r#"..."#)` test fixtures —
// the JSON literals contain `{`/`}` so we can't inline them as the format
// string itself. The duplicate-format pattern is intentional and isolated to
// test-only code.
#[allow(clippy::write_literal)]
mod tests {
    use super::*;
    use std::fs::{create_dir_all, remove_dir_all, OpenOptions};
    use std::io::Write;

    #[test]
    fn extract_cwd_survives_case_folding_that_changes_byte_length() {
        // U+212A KELVIN SIGN is 3 bytes but lowercases to 1-byte 'k'.
        let v = serde_json::json!({ "text": "/\u{212A}\u{212A}\u{212A}\u{212A}\u{212A}\u{212A}/ab/myproj" });
        let _ = extract_cwd_from_antigravity_session(&v, "myproj");
        let v = serde_json::json!({ "cwd": "/Users/me/MyProj/src" });
        assert_eq!(
            extract_cwd_from_antigravity_session(&v, "myproj").as_deref(),
            Some("/Users/me/MyProj")
        );
    }

    #[test]
    fn iso_to_day_rejects_non_ascii_without_panicking() {
        assert_eq!(try_iso_to_day("2026-01-1\u{e9}"), None);
        assert_eq!(
            try_iso_to_day("2026-01-16T18:10:57Z").as_deref(),
            Some("2026-01-16")
        );
    }

    #[test]
    fn complete_jsonl_len_leaves_partial_trailing_line() {
        assert_eq!(complete_jsonl_len(b"{\"a\":1}\n{\"b\":"), 8);
        assert_eq!(complete_jsonl_len(b"{\"a\":1}\n{\"b\":2}"), 15);
        assert_eq!(complete_jsonl_len(b"{\"a\""), 0);
    }

    #[test]
    fn claude_one_hour_cache_writes_are_priced_and_deduped() {
        let dir = temp_dir("claude-1h-writes");
        let path = dir.join("s.jsonl");
        let line = r#"{"type":"assistant","timestamp":"2026-12-20T10:00:00Z","requestId":"r1","message":{"id":"m1","model":"claude-opus-5-5","usage":{"input_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":1000000,"cache_creation":{"ephemeral_5m_input_tokens":400000,"ephemeral_1h_input_tokens":600000},"output_tokens":0}}}"#;
        // Same message twice: the second streaming chunk must replace the first.
        std::fs::write(&path, format!("{line}\n{line}\n")).unwrap();
        let mut cache = ClaudeFileCache::default();
        parse_claude_file_incremental(&path, &mut cache);
        let point = cache.contribution.daily_by_model.values().next().unwrap();
        assert_eq!(point.cache_creation_input_tokens, 1_000_000);
        assert_eq!(point.cache_creation_1h_input_tokens, 600_000);
        // 400k at $5/M + 600k at $8/M
        assert!((point.cost_usd - 6.8).abs() < 1e-9, "{}", point.cost_usd);
        let _ = remove_dir_all(dir);
    }

    #[test]
    fn claude_aggregates_dedupe_messages_across_files() {
        let entry = ClaudeStreamEntry {
            input: 100,
            cache_read: 10,
            cache_create: 5,
            cache_create_1h: 0,
            output: 50,
            cost: 1.0,
            day: "2026-01-01".into(),
            model: "claude-sonnet-5".into(),
        };
        let mut file = ClaudeFileCache::default();
        file.seen_stream_ids.insert("m1:r1".into(), entry.clone());
        file.contribution.input = 100;
        file.contribution.cache_read_input = 10;
        file.contribution.cache_creation_input = 5;
        file.contribution.output = 50;
        file.contribution.total = 155;
        file.contribution.cost = 1.0;
        file.contribution.daily.insert(
            "2026-01-01".into(),
            ClaudeDailyUsagePoint {
                day: "2026-01-01".into(),
                input_tokens: 100,
                cache_read_input_tokens: 10,
                cache_creation_input_tokens: 5,
                output_tokens: 50,
                total_tokens: 155,
                cost_usd: 1.0,
            },
        );
        let mut cache = ClaudeScannerCache::default();
        cache.files.insert("a.jsonl".into(), file.clone());
        cache.files.insert("b.jsonl".into(), file);

        let snap = cache.claude_snapshot();
        assert_eq!(snap.input_tokens, 100);
        assert_eq!(snap.total_tokens, 155);
        assert!((snap.total_cost_usd - 1.0).abs() < 1e-9);
        let daily = cache.claude_daily();
        assert_eq!(daily[0].total_tokens, 155);
    }

    #[test]
    fn codex_vendor_prefix_does_not_shadow_size_suffix() {
        // Regression: the old implementation matched "openai/gpt-5" first and
        // returned "gpt-5", billing mini at 5× and nano at 25× their real rate.
        assert_eq!(normalize_codex_model("openai/gpt-5-mini"), "gpt-5-mini");
        assert_eq!(normalize_codex_model("openai/gpt-5-nano"), "gpt-5-nano");
        assert_eq!(normalize_codex_model("gpt-5-codex"), "gpt-5-codex");
    }

    #[test]
    fn claude_normalization_keeps_version_drops_date() {
        assert_eq!(
            normalize_claude_model("claude-sonnet-4-5-20250929"),
            "claude-sonnet-4-5"
        );
        assert_eq!(
            normalize_claude_model("anthropic/claude-opus-4-1-20250805"),
            "claude-opus-4-1"
        );
        assert_eq!(normalize_claude_model("claude-opus-5"), "claude-opus-5");
    }

    #[test]
    fn claude_normalized_ids_still_price() {
        // The normalized key is what `claude_cost_usd` is called with, so a
        // regression here silently zeroes out every cost figure in the app.
        let model = normalize_claude_model("claude-opus-4-5-20251101");
        assert!(crate::pricing::claude_rates(&model).is_some());
    }

    fn temp_dir(name: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("otm-test-{name}-{}", epoch_ms_now()));
        let _ = remove_dir_all(&base);
        create_dir_all(&base).expect("create temp dir");
        base
    }

    #[test]
    fn model_aliases_normalize() {
        // Normalization now only strips the vendor prefix; the variant survives
        // so the per-model breakdown can distinguish Codex from plain GPT-5.
        // They still price identically — see `pricing::codex_rates`.
        assert_eq!(normalize_codex_model("openai/gpt-5"), "gpt-5");
        assert_eq!(normalize_codex_model("gpt-5-codex"), "gpt-5-codex");
        assert_eq!(
            crate::pricing::codex_rates("gpt-5-codex"),
            crate::pricing::codex_rates("gpt-5")
        );
    }

    #[test]
    fn codex_incremental_delta_works() {
        let dir = temp_dir("codex-incremental");
        let file = dir.join("session.jsonl");
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file)
            .unwrap();
        writeln!(f, "{{\"type\":\"session_meta\",\"session_id\":\"s1\"}}").unwrap();
        writeln!(
            f,
            "{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"input_tokens\":100,\"cached_input_tokens\":20,\"output_tokens\":30}},\"model\":\"gpt-5\"}}}}}}"
        )
        .unwrap();

        let mut cache = CodexFileCache::default();
        parse_codex_file_incremental(&file, &mut cache);
        assert_eq!(cache.contribution.input, 100);
        assert_eq!(cache.contribution.output, 30);

        writeln!(
            f,
            "{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"input_tokens\":150,\"cached_input_tokens\":25,\"output_tokens\":60}},\"model\":\"gpt-5\"}}}}}}"
        )
        .unwrap();
        parse_codex_file_incremental(&file, &mut cache);
        assert_eq!(cache.contribution.input, 150);
        assert_eq!(cache.contribution.output, 60);

        let _ = remove_dir_all(dir);
    }

    #[test]
    fn codex_dedupe_prefers_active_over_archived() {
        let active = CodexContribution {
            session_id: Some("sid-1".to_string()),
            input: 100,
            is_archived: false,
            ..CodexContribution::default()
        };
        let archived = CodexContribution {
            session_id: Some("sid-1".to_string()),
            input: 999,
            is_archived: true,
            ..CodexContribution::default()
        };
        let out = dedupe_codex_contributions(vec![archived, active.clone()]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].input, active.input);
    }

    #[test]
    fn antigravity_session_parsing_v2() {
        let dir = temp_dir("antigravity-v2");
        let file = dir.join("session-1.json");
        let mut f = File::create(&file).unwrap();
        writeln!(
            f,
            "{}",
            r#"{
  "startTime": "2026-03-22T17:25:19.501Z",
  "messages": [
    {
      "type": "user",
      "tokens": { "input": 100, "output": 0, "total": 100 }
    },
    {
      "type": "antigravity",
      "model": "antigravity-3-flash",
      "tokens": { "input": 0, "output": 50, "cached": 10, "total": 60 }
    }
  ]
}"#
        )
        .unwrap();

        let mut cache = AntigravityFileCache::default();
        parse_antigravity_file_incremental(&file, &mut cache);

        assert_eq!(cache.contribution.input, 100);
        assert_eq!(cache.contribution.output, 50);
        assert_eq!(cache.contribution.cache_read, 10);
        assert_eq!(cache.contribution.total, 160);
        // user msg (antigravity-mixed → Flash fallback 0.75 in): 100·0.75/1e6 = 0.000075
        // assistant msg (antigravity-3-flash → 0.50/0.05/3.00):
        //   10 cached·0.05/1e6 + 50 out·3.00/1e6 = 0.0000005 + 0.00015
        assert!((cache.contribution.cost - 0.0002255).abs() < 0.000001);
        assert!(cache.contribution.daily.contains_key("2026-03-22"));

        let _ = remove_dir_all(dir);
    }

    #[test]
    fn claude_chunk_dedupe_by_message_and_request() {
        let dir = temp_dir("claude-dedupe");
        let file = dir.join("session.jsonl");
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file)
            .unwrap();
        // Two identical streaming chunks for the same message — should count once
        writeln!(
            f,
            "{{\"type\":\"assistant\",\"requestId\":\"r1\",\"message\":{{\"id\":\"m1\",\"model\":\"claude-3-7-sonnet\",\"usage\":{{\"input_tokens\":10,\"cache_read_input_tokens\":2,\"cache_creation_input_tokens\":0,\"output_tokens\":3}}}}}}"
        )
        .unwrap();
        writeln!(
            f,
            "{{\"type\":\"assistant\",\"requestId\":\"r1\",\"message\":{{\"id\":\"m1\",\"model\":\"claude-3-7-sonnet\",\"usage\":{{\"input_tokens\":10,\"cache_read_input_tokens\":2,\"cache_creation_input_tokens\":0,\"output_tokens\":3}}}}}}"
        )
        .unwrap();

        let mut cache = ClaudeFileCache::default();
        parse_claude_file_incremental(&file, &mut cache);
        assert_eq!(cache.contribution.input, 10);
        assert_eq!(cache.contribution.output, 3);
        assert_eq!(cache.contribution.deduped_chunks, 1);

        let _ = remove_dir_all(dir);
    }

    #[test]
    fn claude_parser_records_session_metadata() {
        let dir = temp_dir("claude-session-meta");
        let file = dir.join("session.jsonl");
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file)
            .unwrap();
        writeln!(
            f,
            "{{\"type\":\"user\",\"sessionId\":\"s-1\",\"cwd\":\"/work/app\",\"timestamp\":\"2026-10-06T10:00:00Z\"}}"
        )
        .unwrap();
        writeln!(
            f,
            "{{\"type\":\"assistant\",\"sessionId\":\"s-1\",\"cwd\":\"/work/app\",\"timestamp\":\"2026-10-06T10:05:00Z\",\"requestId\":\"r1\",\"message\":{{\"id\":\"m1\",\"model\":\"claude-sonnet-4-5\",\"usage\":{{\"input_tokens\":10,\"cache_read_input_tokens\":40,\"cache_creation_input_tokens\":0,\"output_tokens\":3}}}}}}"
        )
        .unwrap();

        let mut cache = ClaudeFileCache::default();
        parse_claude_file_incremental(&file, &mut cache);
        let c = &cache.contribution;
        assert_eq!(c.session_id.as_deref(), Some("s-1"));
        assert_eq!(c.cwd.as_deref(), Some("/work/app"));
        assert_eq!(c.first_ts, Some(1_791_280_800));
        assert_eq!(c.last_ts, Some(1_791_281_100));
        assert_eq!(c.cache_read_input, 40);

        let _ = remove_dir_all(dir);
    }

    #[test]
    fn claude_streaming_chunks_keep_final_output_tokens() {
        // Claude Code logs multiple streaming chunks per message.
        // The first chunk has a small output_tokens (e.g. 2), intermediate chunks
        // have partial counts, and the last chunk has the final count (e.g. 309).
        // The parser must reflect the LAST chunk's values, not the first.
        let dir = temp_dir("claude-streaming");
        let file = dir.join("session.jsonl");
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file)
            .unwrap();
        // First streaming chunk — small output
        writeln!(
            f,
            "{{\"type\":\"assistant\",\"requestId\":\"r1\",\"message\":{{\"id\":\"m1\",\"model\":\"claude-3-7-sonnet\",\"usage\":{{\"input_tokens\":3,\"cache_read_input_tokens\":100,\"cache_creation_input_tokens\":200,\"output_tokens\":2}}}}}}"
        ).unwrap();
        // Intermediate chunk
        writeln!(
            f,
            "{{\"type\":\"assistant\",\"requestId\":\"r1\",\"message\":{{\"id\":\"m1\",\"model\":\"claude-3-7-sonnet\",\"usage\":{{\"input_tokens\":3,\"cache_read_input_tokens\":100,\"cache_creation_input_tokens\":200,\"output_tokens\":8}}}}}}"
        ).unwrap();
        // Final chunk — full output
        writeln!(
            f,
            "{{\"type\":\"assistant\",\"requestId\":\"r1\",\"message\":{{\"id\":\"m1\",\"model\":\"claude-3-7-sonnet\",\"usage\":{{\"input_tokens\":3,\"cache_read_input_tokens\":100,\"cache_creation_input_tokens\":200,\"output_tokens\":309}}}}}}"
        ).unwrap();
        // Second message — single chunk (no streaming)
        writeln!(
            f,
            "{{\"type\":\"assistant\",\"requestId\":\"r2\",\"message\":{{\"id\":\"m2\",\"model\":\"claude-3-7-sonnet\",\"usage\":{{\"input_tokens\":5,\"cache_read_input_tokens\":50,\"cache_creation_input_tokens\":0,\"output_tokens\":100}}}}}}"
        ).unwrap();

        let mut cache = ClaudeFileCache::default();
        parse_claude_file_incremental(&file, &mut cache);

        // Message m1: final values are input=3, cache_read=100, cache_create=200, output=309
        // Message m2: input=5, cache_read=50, cache_create=0, output=100
        // Totals: input=8, cache_read=150, cache_create=200, output=409
        assert_eq!(cache.contribution.input, 8);
        assert_eq!(cache.contribution.cache_read_input, 150);
        assert_eq!(cache.contribution.cache_creation_input, 200);
        assert_eq!(cache.contribution.output, 409);
        assert_eq!(cache.contribution.deduped_chunks, 2); // two intermediate chunks replaced

        let _ = remove_dir_all(dir);
    }

    #[test]
    fn unknown_model_keeps_tokens_without_cost() {
        assert_eq!(codex_cost_usd("unknown-model", 1000, 0, 500), 0.0);
        assert_eq!(claude_cost_usd("unknown-model", 1000, 0, 0, 500), 0.0);
    }

    #[test]
    fn claude_recent_activity_uses_next_assistant_model() {
        let messages = vec![
            serde_json::json!({
                "type": "user",
                "timestamp": "2026-03-14T02:47:35.799Z",
                "sessionId": "claude-session",
                "cwd": "C:\\Users\\hithe\\Documents\\SIDE_QUESTS\\OpenTokenMonitor",
                "message": { "role": "user", "content": "install binwalk" }
            }),
            serde_json::json!({
                "type": "assistant",
                "timestamp": "2026-03-14T02:47:38.989Z",
                "message": {
                    "model": "claude-opus-4-6",
                    "content": [{ "type": "text", "text": "I can help with that." }]
                }
            }),
        ];

        let entries = collect_claude_recent_entries(&messages);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].prompt, "install binwalk");
        // The version is preserved now — collapsing to "claude-opus" made it
        // impossible to price Opus 4.1 ($15/$75) apart from Opus 4.6 ($5/$25).
        assert_eq!(entries[0].model.as_deref(), Some("claude-opus-4-6"));
        assert_eq!(
            entries[0].response.as_deref(),
            Some("I can help with that.")
        );
    }

    #[test]
    fn claude_oauth_credentials_support_config_dir_location() {
        let dir = temp_dir("claude-config-root");
        let config_root = dir.join("claude");
        create_dir_all(&config_root).unwrap();
        let creds_path = config_root.join(".credentials.json");
        let mut f = File::create(&creds_path).unwrap();
        writeln!(
            f,
            "{}",
            r#"{
  "claudeAiOauth": {
    "accessToken": "test-access-token",
    "refreshToken": "test-refresh-token",
    "expiresAt": 1234567890,
    "scopes": ["org:read"]
  }
}"#
        )
        .unwrap();

        let old_config_dir = std::env::var("CLAUDE_CONFIG_DIR").ok();
        unsafe {
            std::env::set_var("CLAUDE_CONFIG_DIR", config_root.as_os_str());
        }

        let creds = read_claude_oauth_credentials();
        assert_eq!(creds.access_token, "test-access-token");
        assert_eq!(creds.refresh_token.as_deref(), Some("test-refresh-token"));
        assert_eq!(creds.expires_at, Some(1234567890));
        assert_eq!(creds.scopes, vec!["org:read".to_string()]);
        assert_eq!(creds.source_path, creds_path.display().to_string());

        match old_config_dir {
            Some(value) => unsafe {
                std::env::set_var("CLAUDE_CONFIG_DIR", value);
            },
            None => unsafe {
                std::env::remove_var("CLAUDE_CONFIG_DIR");
            },
        }

        let _ = remove_dir_all(dir);
    }

    #[test]
    fn antigravity_chat_lookup_maps_user_index_to_following_model() {
        let session = serde_json::json!({
            "sessionId": "antigravity-session",
            "messages": [
                {
                    "type": "user",
                    "content": [{ "text": "first prompt" }]
                },
                {
                    "type": "antigravity",
                    "model": "antigravity-3-flash-preview"
                },
                {
                    "type": "user",
                    "content": [{ "text": "second prompt" }]
                },
                {
                    "type": "antigravity",
                    "model": "antigravity-2.5-pro"
                }
            ]
        });

        let mut lookup = HashMap::<(String, u64), String>::new();
        insert_antigravity_chat_models_from_session(&session, &mut lookup);

        assert_eq!(
            lookup
                .get(&(String::from("antigravity-session"), 0))
                .map(String::as_str),
            Some("antigravity-3-flash-preview")
        );
        assert_eq!(
            lookup
                .get(&(String::from("antigravity-session"), 1))
                .map(String::as_str),
            Some("antigravity-2.5-pro")
        );
    }

    #[test]
    fn antigravity_recent_activity_captures_latest_reply_text() {
        let session = serde_json::json!({
            "sessionId": "antigravity-session",
            "messages": [
                {
                    "type": "user",
                    "timestamp": "2026-03-14T23:56:31.608Z",
                    "content": [{ "text": "first prompt" }]
                },
                {
                    "type": "antigravity",
                    "timestamp": "2026-03-14T23:56:32.608Z",
                    "content": "planning reply",
                    "model": "antigravity-3-flash-preview"
                },
                {
                    "type": "antigravity",
                    "timestamp": "2026-03-14T23:56:33.608Z",
                    "content": "final reply",
                    "model": "antigravity-3-flash-preview"
                }
            ]
        });

        let entries = collect_antigravity_recent_entries(&session, "opentokenmonitor".to_string());
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].prompt, "first prompt");
        assert_eq!(entries[0].response.as_deref(), Some("final reply"));
        assert_eq!(
            entries[0].model.as_deref(),
            Some("antigravity-3-flash-preview")
        );
    }

    #[test]
    fn codex_recent_reply_prefers_output_text() {
        let json = serde_json::json!({
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "assistant",
                "content": [
                    { "type": "output_text", "text": "first line" },
                    { "type": "output_text", "text": "second line" }
                ]
            }
        });

        assert_eq!(
            extract_codex_assistant_text(&json).as_deref(),
            Some("first line second line")
        );
    }
}
