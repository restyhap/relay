//! Runtime request diagnostics for the chain gateway.
//!
//! The gateway appends one event per upstream attempt (success, rate limit,
//! auth error, timeout, breaker skip) and one chain-level event whenever a
//! request exhausts every step. The log is a bounded ring buffer persisted in
//! the Relay data dir, so it survives the gateway restarts triggered by every
//! chain edit. The diagnostics page turns it into a per-provider/model summary:
//! who failed, how often, why and when.

use crate::discovery::discover;
use crate::scan::scan;
use crate::store::{data_dir, now_millis, read_json, write_bytes};
use crate::types::ModelRelayRetest;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

/// Ring buffer size: enough recent history without unbounded file growth.
pub const MAX_EVENTS: usize = 2000;
/// Default number of events returned to the UI.
pub const DEFAULT_EVENT_LIMIT: usize = 200;

/// One gateway observation.
///
/// `phase` = `step` for an upstream attempt (`model` = `provider/model`) and
/// `chain` for a request that failed on every step (`model` = `relay/<chain>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagEvent {
    pub ts: u64,
    pub chain: String,
    pub model: String,
    pub phase: String,
    pub ok: bool,
    /// `ok` | `rate_limited` | `unauthorized` | `forbidden` | `not_found` |
    /// `server` | `timeout` | `network` | `breaker` | `no_route` | `other`
    pub reason: String,
    pub http: Option<u16>,
    pub detail: Option<String>,
    pub latency_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagTotals {
    /// Logical requests observed: successful requests + exhausted chains.
    pub requests: u64,
    /// Upstream attempts (each retry counts).
    pub attempts: u64,
    pub ok: u64,
    pub step_failures: u64,
    pub rate_limited: u64,
    pub chain_failures: u64,
    pub affected_models: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagModelRow {
    pub model: String,
    pub provider: String,
    pub model_id: String,
    pub total: u64,
    pub ok: u64,
    pub failures: u64,
    pub rate_limited: u64,
    pub unauthorized: u64,
    pub forbidden: u64,
    /// Upstream refused for money reasons (402 / insufficient credits).
    pub billing: u64,
    pub not_found: u64,
    pub server: u64,
    pub timeout: u64,
    pub network: u64,
    pub breaker: u64,
    pub other: u64,
    pub error_rate: f64,
    pub avg_latency_ms: Option<u64>,
    pub last_ok_at: Option<u64>,
    pub last_error_at: Option<u64>,
    pub last_reason: Option<String>,
    pub last_detail: Option<String>,
    /// True when the problem no longer affects routing: the model is disabled,
    /// removed, not referenced by any chain, or has succeeded since the last
    /// error.
    pub resolved: bool,
    /// True when the user dismissed this model's problem. Ignored rows stay
    /// out of the totals and quick fixes until restored, even if they fail
    /// again — that is the point of ignoring a known/temporary issue.
    pub ignored: bool,
    /// Why the row is hidden: `model` for a per-model dismiss, `issue` when a
    /// permanent `(provider, kind)` decision covers it. Empty when visible.
    pub ignored_by: Vec<String>,
    /// Issue kind for a permanent `(provider, kind)` ignore (e.g. `limited`).
    pub ignored_kind: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagSummary {
    pub totals: DiagTotals,
    /// Problem rows first (failures desc, then attempts desc).
    pub models: Vec<DiagModelRow>,
    pub since: Option<u64>,
    pub updated: Option<u64>,
    pub max_events: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagSnapshot {
    pub summary: DiagSummary,
    /// Newest first.
    pub events: Vec<DiagEvent>,
    pub total_events: usize,
}

/// Classify a non-2xx upstream response, mirroring the config audit verdicts so
/// both features use the same vocabulary.
pub fn classify_status(status: u16, body: &str) -> &'static str {
    let lowered = body.to_lowercase();
    match status {
        401 => "unauthorized",
        403 => {
            let transient = lowered.contains("capacity")
                || lowered.contains("rate limit")
                || lowered.contains("usage limit")
                || lowered.contains("quota")
                || lowered.contains("temporarily")
                || lowered.contains("concurrent");
            if transient {
                "rate_limited"
            } else if mentions_billing(&lowered) {
                "billing"
            } else {
                "forbidden"
            }
        }
        402 => "billing",
        404 | 410 => "not_found",
        408 => "timeout",
        429 => "rate_limited",
        400 => {
            if mentions_billing(&lowered) {
                return "billing";
            }
            let missing = lowered.contains("not found")
                || lowered.contains("not available")
                || lowered.contains("disabled")
                || lowered.contains("does not support")
                || lowered.contains("missing tags")
                || lowered.contains("no longer available")
                || lowered.contains("train on request data")
                || lowered.contains("invalid model");
            if missing {
                "not_found"
            } else {
                "server"
            }
        }
        500..=599 => "server",
        _ => "server",
    }
}

/// Money-related wording used by providers that return 400/403 instead of 402.
fn mentions_billing(lowered: &str) -> bool {
    lowered.contains("credit")
        || lowered.contains("balance")
        || lowered.contains("billing")
        || lowered.contains("payment")
        || lowered.contains("topup")
        || lowered.contains("top-up")
        || lowered.contains("insufficient fund")
        || lowered.contains("recharge")
}

/// Classify a transport error (`reqwest`): timeouts are worth separating from
/// connection failures because they usually mean an overloaded upstream.
pub fn classify_transport(message: &str) -> &'static str {
    let lowered = message.to_lowercase();
    if lowered.contains("timed out") || lowered.contains("timeout") || lowered.contains("deadline")
    {
        "timeout"
    } else {
        "network"
    }
}

fn clean_detail(text: &str) -> Option<String> {
    let clean = text.replace(['\n', '\r'], " ");
    let clean = clean.trim();
    if clean.is_empty() {
        return None;
    }
    if clean.chars().count() <= 240 {
        Some(clean.to_string())
    } else {
        Some(format!("{}…", clean.chars().take(240).collect::<String>()))
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct DiagLog {
    #[serde(default)]
    events: Vec<DiagEvent>,
}

/// User-dismissed problems, keyed by `provider/model` so they survive gateway
/// restarts and log trimming. Stored as model → ignored-at (ms).
#[derive(Debug, Default, Serialize, Deserialize)]
struct DiagIgnores {
    #[serde(default)]
    models: BTreeMap<String, u64>,
}

fn log_path() -> PathBuf {
    data_dir().join("request-diag.json")
}

fn ignores_path() -> PathBuf {
    data_dir().join("request-diag-ignored.json")
}

fn global() -> &'static Mutex<DiagLog> {
    static LOG: OnceLock<Mutex<DiagLog>> = OnceLock::new();
    LOG.get_or_init(|| Mutex::new(read_json(&log_path()).unwrap_or_default()))
}

fn ignores() -> &'static Mutex<DiagIgnores> {
    static IGNORES: OnceLock<Mutex<DiagIgnores>> = OnceLock::new();
    IGNORES.get_or_init(|| Mutex::new(read_json(&ignores_path()).unwrap_or_default()))
}

fn persist(log: &DiagLog) {
    if let Ok(bytes) = serde_json::to_vec(log) {
        let _ = write_bytes(&log_path(), &bytes);
    }
}

fn persist_ignores(ignores: &DiagIgnores) {
    if let Ok(bytes) = serde_json::to_vec(ignores) {
        let _ = write_bytes(&ignores_path(), &bytes);
    }
}

fn push_bounded(events: &mut Vec<DiagEvent>, event: DiagEvent) {
    events.push(event);
    if events.len() > MAX_EVENTS {
        let overflow = events.len() - MAX_EVENTS;
        events.drain(0..overflow);
    }
}

fn push(event: DiagEvent) {
    let Ok(mut log) = global().lock() else {
        return;
    };
    push_bounded(&mut log.events, event);
    persist(&log);
}

/// Record a successful upstream attempt.
pub fn record_step_ok(chain: &str, model: &str, http: Option<u16>, latency_ms: u64) {
    push(DiagEvent {
        ts: now_millis(),
        chain: chain.to_string(),
        model: model.to_string(),
        phase: "step".to_string(),
        ok: true,
        reason: "ok".to_string(),
        http,
        detail: None,
        latency_ms,
    });
}

/// Record a failed upstream attempt and return the classified reason so the
/// gateway can reuse it for the chain-level event.
pub fn record_step_failure(
    chain: &str,
    model: &str,
    http: Option<u16>,
    detail: &str,
    latency_ms: u64,
) -> &'static str {
    let reason = match http {
        Some(status) => classify_status(status, detail),
        None => classify_transport(detail),
    };
    push(DiagEvent {
        ts: now_millis(),
        chain: chain.to_string(),
        model: model.to_string(),
        phase: "step".to_string(),
        ok: false,
        reason: reason.to_string(),
        http,
        detail: clean_detail(detail),
        latency_ms,
    });
    reason
}

/// Record a step skipped because its provider is in breaker cooldown.
pub fn record_breaker_skip(chain: &str, model: &str, detail: &str) {
    push(DiagEvent {
        ts: now_millis(),
        chain: chain.to_string(),
        model: model.to_string(),
        phase: "step".to_string(),
        ok: false,
        reason: "breaker".to_string(),
        http: None,
        detail: clean_detail(detail),
        latency_ms: 0,
    });
}

/// Record a request where every step failed (or none was usable).
pub fn record_chain_failure(chain: &str, reason: &str, detail: &str, latency_ms: u64) {
    push(DiagEvent {
        ts: now_millis(),
        chain: chain.to_string(),
        model: format!("relay/{chain}"),
        phase: "chain".to_string(),
        ok: false,
        reason: reason.to_string(),
        http: None,
        detail: clean_detail(detail),
        latency_ms,
    });
}

fn summarize(events: &[DiagEvent]) -> DiagSummary {
    let mut totals = DiagTotals::default();
    let mut rows: BTreeMap<String, DiagModelRow> = BTreeMap::new();
    let mut latencies: BTreeMap<String, (u64, u64)> = BTreeMap::new();

    for event in events {
        if event.phase == "chain" {
            // Only failed requests produce chain-level events.
            totals.requests += 1;
            totals.chain_failures += 1;
            continue;
        }

        totals.attempts += 1;
        if event.ok {
            totals.ok += 1;
            totals.requests += 1;
        } else {
            totals.step_failures += 1;
            if event.reason == "rate_limited" {
                totals.rate_limited += 1;
            }
        }

        let (provider, model_id) = event
            .model
            .split_once('/')
            .map(|(provider, model_id)| (provider.to_string(), model_id.to_string()))
            .unwrap_or_else(|| (String::new(), event.model.clone()));
        let row = rows
            .entry(event.model.clone())
            .or_insert_with(|| DiagModelRow {
                model: event.model.clone(),
                provider,
                model_id,
                ..Default::default()
            });
        row.total += 1;

        if event.ok {
            row.ok += 1;
            row.last_ok_at = Some(event.ts);
            let entry = latencies.entry(event.model.clone()).or_insert((0, 0));
            entry.0 += event.latency_ms;
            entry.1 += 1;
            continue;
        }

        row.failures += 1;
        match event.reason.as_str() {
            "rate_limited" => row.rate_limited += 1,
            "unauthorized" => row.unauthorized += 1,
            "forbidden" => row.forbidden += 1,
            "billing" => row.billing += 1,
            "not_found" => row.not_found += 1,
            "server" => row.server += 1,
            "timeout" => row.timeout += 1,
            "network" => row.network += 1,
            "breaker" => row.breaker += 1,
            _ => row.other += 1,
        }
        row.last_error_at = Some(event.ts);
        row.last_reason = Some(event.reason.clone());
        row.last_detail = event.detail.clone();
    }

    for (key, row) in rows.iter_mut() {
        if row.total > 0 {
            row.error_rate = row.failures as f64 / row.total as f64;
        }
        if let Some((sum, count)) = latencies.get(key) {
            if *count > 0 {
                row.avg_latency_ms = Some(sum / count);
            }
        }
    }

    totals.affected_models = rows.values().filter(|row| row.failures > 0).count() as u64;
    let mut models: Vec<DiagModelRow> = rows.into_values().collect();
    models.sort_by(|a, b| {
        b.failures
            .cmp(&a.failures)
            .then(b.total.cmp(&a.total))
            .then(a.model.cmp(&b.model))
    });

    DiagSummary {
        totals,
        models,
        since: events.first().map(|event| event.ts),
        updated: events.last().map(|event| event.ts),
        max_events: MAX_EVENTS,
    }
}

/// Current summary plus the newest `limit` events.
pub fn snapshot(limit: usize) -> DiagSnapshot {
    let limit = limit.clamp(1, MAX_EVENTS);
    let guard = global().lock();
    let events: &[DiagEvent] = guard
        .as_ref()
        .map(|log| log.events.as_slice())
        .unwrap_or(&[]);
    let total_events = events.len();
    DiagSnapshot {
        summary: summarize(events),
        events: events.iter().rev().take(limit).cloned().collect(),
        total_events,
    }
}

/// Snapshot with per-model `resolved` flags computed from the **current**
/// config + chains, so the UI only surfaces problems that still matter.
pub fn snapshot_resolved(limit: usize) -> DiagSnapshot {
    let mut result = snapshot(limit);
    let chains = crate::chains::load_store();
    let steps: HashSet<String> = chains
        .chains
        .iter()
        .flat_map(|chain| chain.steps.iter().cloned())
        .collect();
    let configs: Vec<crate::ConfigSummary> = discover(None).iter().map(scan).collect();
    let mut models: HashMap<String, bool> = HashMap::new();
    let mut latest_tests: HashMap<String, ModelRelayRetest> = HashMap::new();
    for config in &configs {
        for provider in &config.providers {
            for model in &provider.models {
                let key = format!("{}/{}", provider.id, model.id);
                models.insert(key.clone(), model.disabled);
                if let Some(retest) = model
                    .relay
                    .as_ref()
                    .and_then(|relay| relay.retest.as_ref())
                {
                    let newer = latest_tests
                        .get(&key)
                        .map_or(true, |current| retest.checked_at > current.checked_at);
                    if newer {
                        latest_tests.insert(key, retest.clone());
                    }
                }
            }
        }
    }
    apply_resolution(&mut result.summary, &steps, &models, &latest_tests);
    apply_ignores(&mut result.summary);
    let permanent = crate::permanent_ignores::snapshot();
    apply_issue_set(&mut result.summary, &permanent.issues);
    result
}

/// Problem kinds mirror the UI's quick-fix grouping. Use the latest failure
/// reason so an old 403 cannot keep labeling a model as forbidden after a
/// newer 429 or other failure; fall back to historical counts only when the
/// latest reason is missing/unknown.
pub fn issue_kind(row: &DiagModelRow) -> &'static str {
    if let Some(reason) = row.last_reason.as_deref() {
        match reason {
            "unauthorized" => return "key",
            "billing" => return "billing",
            "forbidden" => return "forbidden",
            "not_found" => return "missing",
            "rate_limited" => return "limited",
            "server" | "timeout" | "network" => return "upstream",
            "breaker" => return "info",
            _ => {}
        }
    }
    if row.unauthorized > 0 {
        "key"
    } else if row.billing > 0 {
        "billing"
    } else if row.forbidden > 0 {
        "forbidden"
    } else if row.not_found > 0 {
        "missing"
    } else if row.rate_limited > 0 {
        "limited"
    } else if row.server + row.timeout + row.network > 0 {
        "upstream"
    } else if row.breaker > 0 {
        "info"
    } else {
        "unknown"
    }
}

fn recompute_affected(summary: &mut DiagSummary) {
    summary.totals.affected_models = summary
        .models
        .iter()
        .filter(|row| row.failures > 0 && !row.resolved)
        .count() as u64;
}

/// Problem keys use the same `provider/model` shape as the rows, so a model
/// stays ignored across restarts and re-discoveries.
fn ignore_key(provider: &str, model_id: &str) -> String {
    format!("{provider}/{model_id}")
}

/// Stamp `ignored` on dismissed rows and keep the headline totals counting
/// only problems that are still open.
fn apply_ignores(summary: &mut DiagSummary) {
    let ignored = ignores()
        .lock()
        .ok()
        .map(|state| state.models.clone())
        .unwrap_or_default();
    apply_ignore_set(summary, &ignored);
}

fn apply_ignore_set(summary: &mut DiagSummary, ignored: &BTreeMap<String, u64>) {
    for row in &mut summary.models {
        if !ignored.contains_key(&ignore_key(&row.provider, &row.model_id)) {
            continue;
        }
        // Dismissed problems are treated as resolved for filtering purposes
        // (quick fixes, tabs, badges), while `ignored` lets the diagnostics
        // table list them behind its "show ignored" toggle.
        row.ignored = true;
        row.resolved = true;
        if !row.ignored_by.iter().any(|reason| reason == "model") {
            row.ignored_by.push("model".into());
        }
    }
    recompute_affected(summary);
}

/// Apply permanent `(provider, kind)` decisions on top of per-model dismissals.
fn apply_issue_set(summary: &mut DiagSummary, ignored: &[crate::IssueIgnore]) {
    if ignored.is_empty() {
        return;
    }
    for row in &mut summary.models {
        if row.failures == 0 {
            continue;
        }
        let kind = issue_kind(row);
        if !ignored
            .iter()
            .any(|entry| entry.provider == row.provider && entry.kind == kind)
        {
            continue;
        }
        row.ignored = true;
        row.resolved = true;
        row.ignored_kind = Some(kind.to_string());
        if !row.ignored_by.iter().any(|reason| reason == "issue") {
            row.ignored_by.push("issue".into());
        }
    }
    recompute_affected(summary);
}

fn apply_resolution(
    summary: &mut DiagSummary,
    steps: &HashSet<String>,
    models: &HashMap<String, bool>,
    latest_tests: &HashMap<String, ModelRelayRetest>,
) {
    for row in &mut summary.models {
        if row.failures == 0 {
            row.resolved = true;
            continue;
        }
        let enabled = models
            .get(&row.model)
            .map(|disabled| !*disabled)
            .unwrap_or(false);
        let in_chain = steps.contains(&row.model);
        // A newer passing model test supersedes older runtime failures. A
        // runtime error after the test is still newer evidence and stays open.
        if let Some(retest) = latest_tests.get(&row.model) {
            let tested_at = retest.checked_at.saturating_mul(1000);
            if retest.status == "usable" && tested_at > row.last_error_at.unwrap_or(0) {
                row.last_ok_at = Some(row.last_ok_at.unwrap_or(0).max(tested_at));
            }
        }
        let recovered = row.last_ok_at.unwrap_or(0) > row.last_error_at.unwrap_or(0);
        row.resolved = !(enabled && in_chain) || recovered;
    }
    recompute_affected(summary);
}

/// Number of failed models that are still enabled **and** used by a chain.
pub fn unresolved_count() -> u64 {
    snapshot_resolved(DEFAULT_EVENT_LIMIT)
        .summary
        .totals
        .affected_models
}

/// Wipe the log (the user pressed 清空记录). Ignored problems are kept:
/// they belong to the user's decisions, not to the log.
pub fn clear() -> DiagSnapshot {
    if let Ok(mut log) = global().lock() {
        log.events.clear();
        persist(&log);
    }
    snapshot_resolved(DEFAULT_EVENT_LIMIT)
}

/// Dismiss the given `provider/model` problems so they stop showing up in
/// quick fixes and totals until they are restored.
pub fn ignore_models(models: &[String]) -> DiagSnapshot {
    if let Ok(mut state) = ignores().lock() {
        let now = now_millis();
        for model in models {
            state.models.insert(model.clone(), now);
        }
        persist_ignores(&state);
    }
    snapshot_resolved(DEFAULT_EVENT_LIMIT)
}

/// Bring dismissed problems back into the open problem list.
pub fn restore_models(models: &[String]) -> DiagSnapshot {
    if let Ok(mut state) = ignores().lock() {
        for model in models {
            state.models.remove(model);
        }
        persist_ignores(&state);
    }
    snapshot_resolved(DEFAULT_EVENT_LIMIT)
}

/// True when `provider/model` was dismissed from 配置诊断 → 快速修复. The
/// gateway consults this so an ignored model stops being routed (and therefore
/// stops producing chain errors) until it is restored.
pub fn model_ignored(model: &str) -> bool {
    ignores()
        .lock()
        .map(|state| state.models.contains_key(model))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_billing_separately_from_server_errors() {
        assert_eq!(
            classify_status(402, "Free models require credit balance above $1"),
            "billing"
        );
        assert_eq!(
            classify_status(403, "insufficient credits, please top up"),
            "billing"
        );
        assert_eq!(
            classify_status(400, "Free plan usage is on-demand only. Add credits"),
            "billing"
        );
        // Capacity wording stays transient, not billing.
        assert_eq!(classify_status(403, "over capacity, retry"), "rate_limited");
        assert_eq!(classify_status(404, "model not found"), "not_found");
        assert_eq!(classify_status(500, "boom"), "server");
    }

    fn event(ts: u64, model: &str, phase: &str, ok: bool, reason: &str, latency: u64) -> DiagEvent {
        DiagEvent {
            ts,
            chain: "daily".into(),
            model: model.into(),
            phase: phase.into(),
            ok,
            reason: reason.into(),
            http: None,
            detail: None,
            latency_ms: latency,
        }
    }

    #[test]
    fn classifies_http_failures() {
        assert_eq!(classify_status(429, "rate limit"), "rate_limited");
        assert_eq!(classify_status(401, "invalid token"), "unauthorized");
        assert_eq!(classify_status(403, "quota exceeded"), "rate_limited");
        assert_eq!(
            classify_status(403, "not available in your region"),
            "forbidden"
        );
        assert_eq!(classify_status(404, "model not found"), "not_found");
        assert_eq!(
            classify_status(400, "model is no longer available"),
            "not_found"
        );
        assert_eq!(classify_status(500, "boom"), "server");
        assert_eq!(classify_status(502, "bad gateway"), "server");
        assert_eq!(classify_status(408, "timeout"), "timeout");
    }

    #[test]
    fn classifies_transport_failures() {
        assert_eq!(
            classify_transport("error sending request: operation timed out"),
            "timeout"
        );
        assert_eq!(classify_transport("connection refused"), "network");
    }

    #[test]
    fn keeps_only_the_newest_events() {
        let mut events = Vec::new();
        for index in 0..(MAX_EVENTS + 5) {
            push_bounded(
                &mut events,
                event(index as u64, "a/1", "step", true, "ok", 10),
            );
        }
        assert_eq!(events.len(), MAX_EVENTS);
        assert_eq!(events.first().map(|event| event.ts), Some(5));
        assert_eq!(
            events.last().map(|event| event.ts),
            Some(MAX_EVENTS as u64 + 4)
        );
    }

    #[test]
    fn summarizes_per_model_and_chain() {
        let events = vec![
            event(1, "a/one", "step", false, "rate_limited", 900),
            event(2, "a/one", "step", false, "rate_limited", 800),
            event(3, "b/two", "step", true, "ok", 500),
            event(4, "b/two", "step", true, "ok", 700),
            event(5, "relay/daily", "chain", false, "rate_limited", 2400),
        ];
        let summary = summarize(&events);
        assert_eq!(summary.totals.requests, 3); // 2 ok steps + 1 exhausted chain
        assert_eq!(summary.totals.attempts, 4);
        assert_eq!(summary.totals.step_failures, 2);
        assert_eq!(summary.totals.rate_limited, 2);
        assert_eq!(summary.totals.chain_failures, 1);
        assert_eq!(summary.totals.affected_models, 1);
        assert_eq!(summary.models.len(), 2);
        // Problem rows come first.
        assert_eq!(summary.models[0].model, "a/one");
        assert_eq!(summary.models[0].failures, 2);
        assert_eq!(summary.models[0].provider, "a");
        assert_eq!(summary.models[0].error_rate, 1.0);
        assert_eq!(
            summary.models[0].last_reason.as_deref(),
            Some("rate_limited")
        );
        assert_eq!(summary.models[1].model, "b/two");
        assert_eq!(summary.models[1].failures, 0);
        assert_eq!(summary.models[1].avg_latency_ms, Some(600));
        assert_eq!(summary.since, Some(1));
        assert_eq!(summary.updated, Some(5));
    }

    #[test]
    fn ignores_hide_open_problems_until_restored() {
        let events = vec![
            event(1, "a/one", "step", false, "rate_limited", 900),
            event(2, "b/two", "step", false, "server", 800),
        ];
        let mut summary = summarize(&events);
        let steps: HashSet<String> = ["a/one".to_string(), "b/two".to_string()]
            .into_iter()
            .collect();
        let models: HashMap<String, bool> =
            [("a/one".to_string(), false), ("b/two".to_string(), false)]
                .into_iter()
                .collect();
        apply_resolution(&mut summary, &steps, &models, &HashMap::new());
        assert_eq!(summary.totals.affected_models, 2);

        let mut ignored = BTreeMap::new();
        ignored.insert("a/one".to_string(), 1);
        apply_ignore_set(&mut summary, &ignored);
        let one = summary
            .models
            .iter()
            .find(|row| row.model == "a/one")
            .expect("row");
        assert!(one.ignored);
        assert!(one.resolved);
        assert_eq!(summary.totals.affected_models, 1);

        let mut summary = summarize(&events);
        apply_resolution(&mut summary, &steps, &models, &HashMap::new());
        apply_ignore_set(&mut summary, &BTreeMap::new());
        let one = summary
            .models
            .iter()
            .find(|row| row.model == "a/one")
            .expect("row");
        assert!(!one.ignored);
        assert!(!one.resolved);
        assert_eq!(summary.totals.affected_models, 2);
    }

    #[test]
    fn permanent_issue_ignores_hide_matching_provider_and_kind() {
        let events = vec![
            event(1, "a/one", "step", false, "rate_limited", 900),
            event(2, "a/two", "step", false, "rate_limited", 800),
            event(3, "b/two", "step", false, "server", 700),
        ];
        let steps: HashSet<String> = ["a/one", "a/two", "b/two"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let models: HashMap<String, bool> = steps.iter().map(|key| (key.clone(), false)).collect();

        let mut summary = summarize(&events);
        apply_resolution(&mut summary, &steps, &models, &HashMap::new());
        assert_eq!(summary.totals.affected_models, 3);

        let ignores = vec![crate::IssueIgnore {
            provider: "a".into(),
            kind: "limited".into(),
            ignored_at: 1,
        }];
        apply_issue_set(&mut summary, &ignores);

        for model in ["a/one", "a/two"] {
            let row = summary
                .models
                .iter()
                .find(|row| row.model == model)
                .expect("row");
            assert!(row.ignored);
            assert!(row.resolved);
            assert_eq!(row.ignored_kind.as_deref(), Some("limited"));
            assert!(row.ignored_by.iter().any(|reason| reason == "issue"));
        }
        let other = summary
            .models
            .iter()
            .find(|row| row.model == "b/two")
            .expect("row");
        assert!(!other.ignored);
        assert_eq!(summary.totals.affected_models, 1);
    }

    #[test]
    fn mixed_row_kind_follows_the_quick_fix_order() {
        // `issue_kind` and the UI's `rowKind` use the same precedence: a row
        // with both server and rate_limited failures is `limited`, so a
        // `(provider, limited)` permanent ignore hides the whole card.
        let events = vec![
            event(1, "a/one", "step", false, "server", 700),
            event(2, "a/one", "step", false, "rate_limited", 900),
        ];
        let steps: HashSet<String> = ["a/one".to_string()].into_iter().collect();
        let models: HashMap<String, bool> = steps.iter().map(|key| (key.clone(), false)).collect();
        let mut summary = summarize(&events);
        apply_resolution(&mut summary, &steps, &models, &HashMap::new());
        assert_eq!(issue_kind(&summary.models[0]), "limited");

        let ignores = vec![crate::IssueIgnore {
            provider: "a".into(),
            kind: "limited".into(),
            ignored_at: 1,
        }];
        apply_issue_set(&mut summary, &ignores);
        assert!(summary.models[0].ignored);
        assert_eq!(summary.models[0].ignored_kind.as_deref(), Some("limited"));
        assert_eq!(summary.totals.affected_models, 0);
    }

    fn retest(status: &str, checked_at: u64) -> ModelRelayRetest {
        ModelRelayRetest {
            status: status.into(),
            http_status: Some(200),
            latency_ms: 500,
            attempts: 1,
            detail: None,
            listed: Some(true),
            origin: "enabled".into(),
            checked_at,
        }
    }

    #[test]
    fn latest_usable_retest_supersedes_older_runtime_failures() {
        let events = vec![
            event(1_000, "a/one", "step", false, "forbidden", 700),
            event(2_000, "a/one", "step", false, "forbidden", 700),
        ];
        let steps: HashSet<String> = ["a/one".to_string()].into_iter().collect();
        let models: HashMap<String, bool> =
            [("a/one".to_string(), false)].into_iter().collect();
        let mut summary = summarize(&events);
        let tests = HashMap::from([("a/one".to_string(), retest("usable", 3))]);
        apply_resolution(&mut summary, &steps, &models, &tests);
        let row = &summary.models[0];
        assert!(row.resolved);
        assert_eq!(row.last_ok_at, Some(3_000));
        assert_eq!(summary.totals.affected_models, 0);

        // A runtime failure after the test is newer evidence and stays open.
        let events = vec![event(4_000, "a/one", "step", false, "rate_limited", 300)];
        let mut summary = summarize(&events);
        apply_resolution(&mut summary, &steps, &models, &tests);
        assert!(!summary.models[0].resolved);
        assert_eq!(summary.totals.affected_models, 1);

        // An older test cannot clear a newer runtime failure.
        let events = vec![event(4_000, "a/one", "step", false, "forbidden", 700)];
        let mut summary = summarize(&events);
        apply_resolution(&mut summary, &steps, &models, &tests);
        assert!(!summary.models[0].resolved);
        assert_eq!(summary.totals.affected_models, 1);
    }

    #[test]
    fn issue_kind_uses_latest_failure_reason() {
        let events = vec![
            event(1_000, "a/one", "step", false, "forbidden", 700),
            event(2_000, "a/one", "step", false, "rate_limited", 300),
        ];
        let summary = summarize(&events);
        assert_eq!(issue_kind(&summary.models[0]), "limited");
    }
}
