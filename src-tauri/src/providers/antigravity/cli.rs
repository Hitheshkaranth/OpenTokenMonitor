use crate::usage::models::{
    DataProvenance, DataSource, ProviderId, UsageSnapshot, UsageWindow, WindowType,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::{
    path::PathBuf,
    sync::OnceLock,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

#[derive(Deserialize)]
struct Response {
    status: String,
    command: Option<CommandData>,
}
#[derive(Deserialize)]
struct CommandData {
    data: Data,
}
#[derive(Deserialize)]
struct Data {
    groups: Vec<Group>,
}
#[derive(Deserialize)]
struct Group {
    name: String,
    buckets: Vec<Bucket>,
}
#[derive(Deserialize)]
struct Bucket {
    id: String,
    window: String,
    remaining_fraction: Option<f64>,
    reset_time: Option<DateTime<Utc>>,
    #[serde(default)]
    disabled: bool,
}

fn parse(bytes: &[u8]) -> Result<UsageSnapshot, String> {
    let response: Response =
        serde_json::from_slice(bytes).map_err(|_| "Invalid CLI quota response".to_string())?;
    if response.status != "SUCCESS" {
        return Err("Antigravity CLI quota request failed".into());
    }
    let data = response.command.ok_or("Missing CLI quota data")?.data;
    let mut windows = Vec::new();
    for group in data.groups {
        for bucket in group.buckets {
            let kind = match bucket.window.as_str() {
                "5h" => WindowType::FiveHour,
                "weekly" => WindowType::Weekly,
                "daily" => WindowType::Daily,
                "monthly" => WindowType::Monthly,
                _ => continue,
            };
            let fraction = bucket
                .remaining_fraction
                .filter(|v| v.is_finite() && (0.0..=1.0).contains(v));
            if !bucket.disabled && fraction.is_none() {
                return Err("Invalid CLI quota fraction".into());
            }
            let mut window = UsageWindow::percent(
                kind,
                (1.0 - fraction.unwrap_or(0.0)) * 100.0,
                bucket.reset_time,
                group.name.clone(),
            );
            window.quota_id = Some(bucket.id);
            window.group = Some(group.name.clone());
            window.disabled = bucket.disabled;
            windows.push(window);
        }
    }
    if windows.is_empty() {
        return Err("CLI returned no quota buckets".into());
    }
    Ok(UsageSnapshot {
        provider: ProviderId::Antigravity,
        windows,
        credits: None,
        plan: None,
        fetched_at: Utc::now(),
        source: DataSource::Cli,
        provenance: DataProvenance::Official,
        stale: false,
    })
}

/// GUI launches often get a minimal PATH, so the usual install directories are
/// checked as well.
pub(super) fn executable() -> Option<PathBuf> {
    let name = if cfg!(windows) { "agy.exe" } else { "agy" };
    let mut dirs_to_check: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).collect())
        .unwrap_or_default();
    if let Some(home) = dirs::home_dir() {
        dirs_to_check.push(home.join(".local").join("bin"));
    }
    if cfg!(target_os = "macos") {
        dirs_to_check.push("/opt/homebrew/bin".into());
        dirs_to_check.push("/usr/local/bin".into());
    }
    dirs_to_check
        .into_iter()
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

struct Cache {
    checked: Instant,
    result: Result<UsageSnapshot, String>,
    last_good: Option<UsageSnapshot>,
}
static CACHE: OnceLock<Mutex<Option<Cache>>> = OnceLock::new();
async fn run(path: Option<PathBuf>, timeout: Duration) -> Result<UsageSnapshot, String> {
    let path = path.ok_or("Antigravity CLI not found")?;
    let mut command = tokio::process::Command::new(path);
    command
        .args(["usage", "--json"])
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let output = tokio::time::timeout(timeout, command.output())
        .await
        .map_err(|_| "Antigravity CLI timed out")?
        .map_err(|_| "Could not start Antigravity CLI")?;
    if !output.status.success() {
        return Err("Antigravity CLI quota request failed".to_string());
    }
    parse(&output.stdout)
}

async fn cached<F, Fut>(
    cache: &Mutex<Option<Cache>>,
    ttl: Duration,
    runner: F,
) -> Result<UsageSnapshot, String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<UsageSnapshot, String>>,
{
    let mut guard = cache.lock().await;
    if let Some(cache) = guard.as_ref() {
        if cache.checked.elapsed() < ttl {
            return cache.result.clone();
        }
    }
    let previous = guard.as_ref().and_then(|c| c.last_good.clone());
    let result = runner().await;
    let last_good = result.as_ref().ok().cloned().or(previous);
    let result = result.or_else(|error| {
        if let Some(mut old) = last_good.clone() {
            old.stale = true;
            Ok(old)
        } else {
            Err(error)
        }
    });
    *guard = Some(Cache {
        checked: Instant::now(),
        result: result.clone(),
        last_good,
    });
    result
}

pub async fn fetch() -> Result<UsageSnapshot, String> {
    cached(
        CACHE.get_or_init(|| Mutex::new(None)),
        Duration::from_secs(30),
        || run(executable(), Duration::from_secs(20)),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_groups_and_disabled_buckets() {
        let data = br#"{"status":"SUCCESS","command":{"data":{"groups":[{"name":"Gemini","buckets":[{"id":"gemini-5h","window":"5h","remaining_fraction":0.8253296613693237},{"id":"gemini-weekly","window":"weekly","remaining_fraction":0.15}]},{"name":"Claude/GPT","buckets":[{"id":"3p-weekly","window":"weekly","remaining_fraction":0},{"id":"3p-5h","window":"5h","remaining_fraction":1,"disabled":true}]},{"name":"Future","buckets":[{"id":"future-5h","window":"5h","remaining_fraction":0.5}]}]}}}"#;
        let snapshot = parse(data).unwrap();
        assert_eq!(snapshot.windows.len(), 5);
        assert!((snapshot.windows[0].utilization - 17.46703386306763).abs() < 1e-10);
        assert!(snapshot.windows[3].disabled);
        assert_eq!(snapshot.windows[2].utilization, 100.0);
        assert!(snapshot.windows[0].resets_at.is_none());
    }
    #[test]
    fn rejects_bad_json_and_auth_failure() {
        assert!(parse(b"bad").is_err());
        assert!(parse(br#"{"status":"ERROR"}"#).is_err());
    }
    fn fixture() -> UsageSnapshot {
        parse(br#"{"status":"SUCCESS","command":{"data":{"groups":[{"name":"Gemini","buckets":[{"id":"gemini-5h","window":"5h","remaining_fraction":0.5}]}]}}}"#).unwrap()
    }

    #[tokio::test]
    async fn missing_executable_is_unavailable() {
        assert!(run(None, Duration::from_secs(1)).await.is_err());
        assert!(run(
            Some(PathBuf::from("/nonexistent/agy")),
            Duration::from_secs(1)
        )
        .await
        .is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn subprocess_timeout() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("agy");
        std::fs::write(&script, "#!/bin/sh\nexec sleep 10\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            run(Some(script), Duration::from_millis(50))
                .await
                .unwrap_err(),
            "Antigravity CLI timed out"
        );
    }

    #[tokio::test]
    async fn stale_cache_retains_verified_timestamp() {
        let cache = Mutex::new(None);
        let first = cached(&cache, Duration::ZERO, || async { Ok(fixture()) })
            .await
            .unwrap();
        let stale = cached(&cache, Duration::ZERO, || async { Err("failed".into()) })
            .await
            .unwrap();
        assert!(stale.stale);
        assert_eq!(stale.fetched_at, first.fetched_at);
        let empty = Mutex::new(None);
        assert!(
            cached(&empty, Duration::ZERO, || async { Err("failed".into()) })
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn concurrent_fetches_share_one_request() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cache = Mutex::new(None);
        let calls = AtomicUsize::new(0);
        let run_once = || async {
            calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(20)).await;
            Ok(fixture())
        };
        let (a, b) = tokio::join!(
            cached(&cache, Duration::from_secs(30), run_once),
            cached(&cache, Duration::from_secs(30), run_once)
        );
        assert!(a.is_ok() && b.is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
