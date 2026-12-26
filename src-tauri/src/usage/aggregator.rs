use std::collections::HashMap;
use std::sync::OnceLock;

use crate::providers::registry::ProviderRegistry;
use crate::providers::{FetchContext, UsageProvider};
use crate::usage::models::{DataProvenance, DataSource, ProviderId, UsageSnapshot};
use crate::usage::store::UsageStore;
use chrono::{Duration, Utc};
use tracing::debug;

/// How long a freshly-fetched live snapshot is reused instead of re-fetching.
///
/// Four independent code paths kick off a refresh during startup — the Tauri
/// `setup` hook, the poll scheduler's first tick, the React bootstrap in
/// `useUsageData`, and `App.tsx` — so every provider was getting hit three or
/// four times within a second of launch. Anthropic answers that burst with a
/// 429, which then puts the Claude provider straight into backoff on a cold
/// start, exactly when it has no cached snapshot to fall back on.
const COALESCE_WINDOW_SECS: i64 = 10;

/// Per-provider single-flight locks.
///
/// The freshness check alone is not enough: genuinely simultaneous callers all
/// miss the store before any of them writes to it. Serializing per provider
/// means the first caller performs the fetch and the rest fall through to the
/// freshness check and reuse its result.
fn refresh_locks() -> &'static HashMap<ProviderId, tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<HashMap<ProviderId, tokio::sync::Mutex<()>>> = OnceLock::new();
    LOCKS.get_or_init(|| {
        ProviderId::all()
            .into_iter()
            .map(|id| (id, tokio::sync::Mutex::new(())))
            .collect()
    })
}

/// A live snapshot this recent is worth reusing rather than re-fetching.
fn is_fresh_live(snapshot: &UsageSnapshot) -> bool {
    !snapshot.stale
        && !matches!(snapshot.source, DataSource::LocalLog)
        && (Utc::now() - snapshot.fetched_at) < Duration::seconds(COALESCE_WINDOW_SECS)
}

// Refresh one provider end-to-end: fetch current usage, persist it, then persist
// optional cost history if the provider exposes any.
pub async fn refresh_provider(
    registry: &ProviderRegistry,
    store: &UsageStore,
    provider: ProviderId,
    ctx: &FetchContext,
) -> Result<UsageSnapshot, String> {
    let provider_impl = registry
        .get(provider)
        .ok_or_else(|| format!("Provider {provider:?} not registered"))?;

    // Hold the per-provider lock across the fetch so concurrent callers
    // coalesce onto one network round trip instead of racing each other.
    let _guard = match refresh_locks().get(&provider) {
        Some(lock) => Some(lock.lock().await),
        None => None,
    };

    if let Some(previous) = store.get_snapshot(provider)? {
        if is_fresh_live(&previous) {
            debug!(
                "[{}] reusing snapshot fetched {}s ago instead of re-fetching",
                provider.as_str(),
                (Utc::now() - previous.fetched_at).num_seconds()
            );
            return Ok(previous);
        }
    }

    let snapshot = match provider_impl.fetch_usage(ctx).await {
        Ok(snapshot) => snapshot,
        Err(err) if provider == ProviderId::Antigravity => {
            // A verified quota remains useful across application restarts, but
            // must never be presented as a current reading after a failure.
            match store.get_snapshot(provider)? {
                Some(mut previous)
                    if matches!(previous.provenance, DataProvenance::Official)
                        && !previous.windows.is_empty() =>
                {
                    previous.stale = true;
                    previous
                }
                _ => {
                    // Cost history comes from local logs, so keep it current
                    // even when no quota source is reachable.
                    refresh_cost_history(provider_impl.as_ref(), store, provider).await?;
                    return Err(err);
                }
            }
        }
        Err(err) => return Err(err),
    };
    if matches!(snapshot.source, DataSource::LocalLog)
        && matches!(snapshot.provenance, DataProvenance::DerivedLocal)
    {
        if let Some(mut previous) = store.get_snapshot(provider)? {
            let has_recent_live_snapshot = !matches!(previous.source, DataSource::LocalLog)
                && (Utc::now() - previous.fetched_at) < Duration::hours(24);
            if has_recent_live_snapshot {
                previous.stale = true;
                return Ok(previous);
            }
        }
    }
    store.save_snapshot(&snapshot)?;
    if let Err(err) = store.append_snapshot_history(&snapshot) {
        tracing::warn!(
            "[{}] failed to record snapshot history: {err}",
            provider.as_str()
        );
    }

    refresh_cost_history(provider_impl.as_ref(), store, provider).await?;

    Ok(snapshot)
}

async fn refresh_cost_history(
    provider_impl: &dyn UsageProvider,
    store: &UsageStore,
    provider: ProviderId,
) -> Result<(), String> {
    // Backfill a year of history on the first refresh of each provider in this
    // process so 90d views are populated; afterwards only the recent window
    // needs re-upserting.
    let days = if first_history_refresh(provider) {
        365
    } else {
        30
    };
    let history = provider_impl.fetch_cost_history(days).await?;
    if !history.is_empty() {
        store.save_cost_entries(&history)?;
    }
    Ok(())
}

fn first_history_refresh(provider: ProviderId) -> bool {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    static DONE: OnceLock<Mutex<HashSet<ProviderId>>> = OnceLock::new();
    DONE.get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .map(|mut done| done.insert(provider))
        .unwrap_or(false)
}

// Refresh every provider but keep partial success useful. The UI can still render
// when one provider fails, so only fail the whole call when every provider fails.
pub async fn refresh_all(
    registry: &ProviderRegistry,
    store: &UsageStore,
    ctx: &FetchContext,
) -> Result<Vec<UsageSnapshot>, String> {
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for provider in ProviderId::all() {
        match refresh_provider(registry, store, provider, ctx).await {
            Ok(snapshot) => out.push(snapshot),
            Err(err) => errors.push(format!("{}: {}", provider.as_str(), err)),
        }
    }

    if out.is_empty() {
        if errors.is_empty() {
            return Err("No providers produced usage data".to_string());
        }
        return Err(format!(
            "All providers failed to refresh. {}",
            errors.join(" | ")
        ));
    }
    if !errors.is_empty() {
        tracing::warn!("partial refresh failure: {}", errors.join(" | "));
    }

    Ok(out)
}
