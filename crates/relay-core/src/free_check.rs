//! Background free-model verification jobs.
//!
//! Runs one tiny probe per model (enabled **and** disabled) with a global
//! start-rate limiter and small concurrency (model inference overlaps, request
//! starts stay within the per-minute quota). Progress is reported through a
//! callback so the Tauri layer can forward it to the webview. When the run
//! finishes (and was not cancelled):
//!
//! - verified-free models are marked `cost 0` in the config so the UI shows a
//!   free badge and the user can select them;
//! - selection is **not** changed: the user decides what to enable.

use crate::probe::{free_probe_target, probe_model_cost, FreeModelCheck, FreeModelReport};
use crate::provider::mark_verified_free;
use crate::store::{data_dir, now_secs, read_json, write_json};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// Max concurrent in-flight probes. Rate limiting is handled by the start-rate
/// limiter; this only overlaps model latency.
pub const FREE_CHECK_CONCURRENCY: usize = 3;
/// Minimum spacing between request starts, so a long run never bursts past the
/// per-minute quota of free tiers (≈20 requests/min).
pub const FREE_CHECK_RATE_MS: u64 = 3_000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FreeCheckEvent {
    pub config_path: String,
    pub provider_id: String,
    pub done: usize,
    pub total: usize,
    pub last_model: Option<String>,
    pub last_status: Option<String>,
    pub finished: bool,
    pub cancelled: bool,
    pub error: Option<String>,
    pub report: Option<FreeModelReport>,
}

pub type ProgressSink = Arc<dyn Fn(FreeCheckEvent) + Send + Sync>;

#[derive(Debug, Default)]
struct RateLimiter {
    last_start: Mutex<Option<Instant>>,
}

impl RateLimiter {
    /// Reserve the next request start, sleeping until the quota window allows
    /// it. Sleeps in small slices so cancellation stays responsive.
    async fn acquire(&self, cancel: &AtomicBool) {
        loop {
            let wait = {
                let mut last = self.last_start.lock().await;
                let now = Instant::now();
                let target = last.map_or(now, |t| t + Duration::from_millis(FREE_CHECK_RATE_MS));
                if target <= now {
                    *last = Some(now);
                    None
                } else {
                    Some(target.duration_since(now))
                }
            };
            let Some(mut remaining) = wait else {
                return;
            };
            while remaining > Duration::ZERO {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let step = remaining.min(Duration::from_millis(200));
                tokio::time::sleep(step).await;
                remaining = remaining.saturating_sub(step);
            }
        }
    }
}

/// Run the whole verification in the background. Emits a progress event after
/// every model and a final event with the report. Unless cancelled, applies
/// the result to the config and returns the report.
pub async fn run_free_check(
    config_path: &Path,
    provider_id: &str,
    cancel: Arc<AtomicBool>,
    on_event: ProgressSink,
) -> Result<FreeModelReport, String> {
    let config_path_string = config_path.to_string_lossy().to_string();
    let provider_string = provider_id.to_string();
    let emit = |event: FreeCheckEvent| on_event(event);

    let emit_error = |message: String| {
        emit(FreeCheckEvent {
            config_path: config_path_string.clone(),
            provider_id: provider_string.clone(),
            done: 0,
            total: 0,
            last_model: None,
            last_status: None,
            finished: true,
            cancelled: false,
            error: Some(message.clone()),
            report: None,
        });
        message
    };

    let _guard = crate::probe_guard::acquire(config_path, provider_id).await;
    let target = match free_probe_target(config_path, provider_id) {
        Ok(target) => target,
        Err(error) => return Err(emit_error(error)),
    };
    let total = target.models.len();
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(75))
        .user_agent(concat!("relay/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|err| emit_error(format!("创建 HTTP 客户端失败：{err}")))?;

    let done_counter = Arc::new(AtomicUsize::new(0));
    let limiter = Arc::new(RateLimiter::default());
    let mut handles = Vec::with_capacity(total);
    for (index, (model_key, upstream)) in target.models.clone().into_iter().enumerate() {
        let client = client.clone();
        let cancel = cancel.clone();
        let limiter = limiter.clone();
        let done_counter = done_counter.clone();
        let base = target.base.clone();
        let style = target.auth_style.clone();
        let key = target.api_key.clone();
        let emit = on_event.clone();
        let config_path_string = config_path_string.clone();
        let provider_string = provider_string.clone();
        handles.push(tokio::task::spawn(async move {
            // Initial stagger spreads starts across the quota window even when
            // concurrency slots free up at the same time.
            tokio::time::sleep(Duration::from_millis(
                (index as u64 % 8) * (FREE_CHECK_RATE_MS / 4),
            ))
            .await;
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            limiter.acquire(&cancel).await;
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let check = probe_model_cost(
                &client,
                &base,
                &style,
                key.as_deref(),
                &model_key,
                &upstream,
            )
            .await;
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let done = done_counter.fetch_add(1, Ordering::Relaxed) + 1;
            emit(FreeCheckEvent {
                config_path: config_path_string,
                provider_id: provider_string,
                done,
                total,
                last_model: Some(check.model_id.clone()),
                last_status: Some(check.status.clone()),
                finished: false,
                cancelled: false,
                error: None,
                report: None,
            });
            Some(check)
        }));
    }

    let mut checks: Vec<FreeModelCheck> = Vec::new();
    for handle in handles {
        match handle.await {
            Ok(Some(check)) => checks.push(check),
            Ok(None) => {}
            Err(err) => return Err(emit_error(format!("检测任务失败：{err}"))),
        }
    }

    let cancelled = cancel.load(Ordering::Relaxed);
    let mut report = FreeModelReport {
        provider_id: provider_string.clone(),
        endpoint: format!("{}/chat/completions", target.base),
        auth_source: target.auth_source.clone(),
        checked: checks.len(),
        free: Vec::new(),
        billed: Vec::new(),
        dead: Vec::new(),
        unknown: Vec::new(),
        errors: Vec::new(),
        verified_free: Vec::new(),
        duration_ms: 0,
    };
    for check in checks {
        match check.status.as_str() {
            "ok" => {
                report.free.push(check.model_id.clone());
                report.verified_free.push(check.model_id.clone());
            }
            "billed" => report.billed.push(check),
            "dead" => report.dead.push(check),
            "unknown" => report.unknown.push(check),
            _ => report.errors.push(check),
        }
    }

    let mut error: Option<String> = None;
    if !cancelled {
        // Mark verified free for the badge; never change the selection — the
        // user picks from the badged list.
        if let Err(err) = mark_verified_free(config_path, provider_id, &report.verified_free) {
            error = Some(err);
        }
    }

    let finished_event = FreeCheckEvent {
        config_path: config_path_string.clone(),
        provider_id: provider_string.clone(),
        done: report.checked,
        total,
        last_model: None,
        last_status: None,
        finished: true,
        cancelled,
        error: error.clone(),
        report: Some(report.clone()),
    };
    emit(finished_event);
    match error {
        Some(message) => Err(message),
        None => Ok(report),
    }
}

// ---------- per-model result cache ----------

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedFreeCheck {
    pub checked_at: u64,
    pub status: String,
    pub cost: Option<f64>,
}

fn cache_path() -> PathBuf {
    data_dir().join("free_checks.json")
}

/// Persist per-model results so the UI can badge models from verified data.
pub fn save_free_cache(
    config_path: &str,
    provider_id: &str,
    checks: &[FreeModelCheck],
) -> Result<(), String> {
    let path = cache_path();
    let mut map: BTreeMap<String, CachedFreeCheck> = read_json(&path).unwrap_or_default();
    for check in checks {
        let key = format!("{config_path}|{provider_id}|{}", check.model_id);
        map.insert(
            key,
            CachedFreeCheck {
                checked_at: now_secs(),
                status: check.status.clone(),
                cost: check.cost,
            },
        );
    }
    write_json(&path, &map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rate_limiter_spaces_starts() {
        let limiter = RateLimiter::default();
        let cancel = AtomicBool::new(false);
        let start = Instant::now();
        limiter.acquire(&cancel).await;
        limiter.acquire(&cancel).await;
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(FREE_CHECK_RATE_MS));
    }
}
