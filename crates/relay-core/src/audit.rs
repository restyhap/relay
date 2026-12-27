//! Config health audit: probe every enabled model with a tiny chat request,
//! classify the failures and (optionally) disable the permanently broken ones
//! so the written `opencode.jsonc` only exposes usable models.
//!
//! Verdicts:
//! - `ok`            — answered
//! - `rate_limited`  — 429 / capacity messages (transient, keep enabled)
//! - `unauthorized`  — 401, the provider key is invalid
//! - `forbidden`     — 403 without capacity wording (plan/region/permission)
//! - `not_found`     — 400/404/410 "model not found / disabled / not supported"
//! - `server`        — 5xx from the upstream (transient)
//! - `network`       — timeout / connection error (transient)

use crate::agent_http::{apply_nous_request_tags, user_agent, with_session};
use crate::secrets::resolve_for_provider;
use jsonc_parser::parse_to_serde_value;
use serde::Serialize;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditRow {
    pub provider: String,
    pub model: String,
    pub verdict: String,
    pub http: Option<u16>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditReport {
    pub tested: usize,
    pub ok: usize,
    pub disabled: Vec<String>,
    pub skipped: usize,
    pub rows: Vec<AuditRow>,
}

struct Target {
    provider: String,
    model: String,
    base_url: String,
    auth_style: String,
    key: Option<String>,
}

fn targets(config_path: &Path, only_provider: Option<&str>) -> Result<Vec<Target>, String> {
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let providers = root
        .get("providers")
        .or_else(|| root.get("provider"))
        .and_then(Value::as_object)
        .ok_or("配置中没有 providers / provider")?;

    let mut out = Vec::new();
    for (provider_id, provider) in providers {
        if provider_id == "relay" {
            continue;
        }
        if let Some(only) = only_provider {
            if provider_id != only {
                continue;
            }
        }
        let Some(provider) = provider.as_object() else {
            continue;
        };
        let settings = provider
            .get("settings")
            .or_else(|| provider.get("options"))
            .and_then(Value::as_object);
        let Some(base_url) = settings
            .and_then(|c| c.get("baseURL").or_else(|| c.get("baseUrl")))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let package = provider
            .get("package")
            .or_else(|| provider.get("npm"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let auth_style = if package.contains("anthropic") || base_url.contains("anthropic") {
            "anthropic"
        } else if package.contains("google") || base_url.contains("googleapis") {
            "google"
        } else {
            "openai"
        };
        let key = resolve_for_provider(config_path, provider_id).secret;
        let Some(models) = provider.get("models").and_then(Value::as_object) else {
            continue;
        };
        for (model_id, model) in models {
            if model
                .get("disabled")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            out.push(Target {
                provider: provider_id.clone(),
                model: model_id.clone(),
                base_url: base_url.trim_end_matches('/').to_string(),
                auth_style: auth_style.to_string(),
                key: key.clone(),
            });
        }
    }
    Ok(out)
}

fn classify(status: u16, body: &str) -> (&'static str, Option<String>) {
    let lowered = body.to_lowercase();
    let detail = Some(truncate(body, 200)).filter(|text| !text.is_empty());
    match status {
        200..=299 => ("ok", None),
        401 => ("unauthorized", detail),
        403 => {
            let transient = lowered.contains("capacity")
                || lowered.contains("rate limit")
                || lowered.contains("usage limit")
                || lowered.contains("quota")
                || lowered.contains("temporarily")
                || lowered.contains("concurrent");
            if transient {
                ("rate_limited", detail)
            } else {
                ("forbidden", detail)
            }
        }
        404 | 410 => ("not_found", detail),
        429 => ("rate_limited", detail),
        400 => {
            let missing = lowered.contains("not found")
                || lowered.contains("not available")
                || lowered.contains("disabled")
                || lowered.contains("does not support")
                || lowered.contains("missing tags")
                || lowered.contains("no longer available")
                || lowered.contains("train on request data")
                || lowered.contains("invalid model");
            if missing {
                ("not_found", detail)
            } else {
                ("server", detail)
            }
        }
        500..=599 => ("server", detail),
        _ => ("server", detail),
    }
}

fn truncate(text: &str, max: usize) -> String {
    let clean = text.replace('\n', " ");
    if clean.chars().count() <= max {
        clean
    } else {
        format!("{}…", clean.chars().take(max).collect::<String>())
    }
}

/// Probe enabled models. `disable_broken` additionally flips `disabled: true`
/// for unauthorized / forbidden / not_found verdicts (one snapshot per
/// provider) and records the verdict in the scorebook.
pub async fn audit_models(
    config_path: &Path,
    only_provider: Option<&str>,
    disable_broken: bool,
) -> Result<AuditReport, String> {
    let targets = targets(config_path, only_provider)?;
    let mut providers: Vec<String> = targets.iter().map(|target| target.provider.clone()).collect();
    providers.sort();
    providers.dedup();
    let mut _guards = Vec::new();
    for provider in &providers {
        _guards.push(crate::probe_guard::acquire(config_path, provider).await);
    }
    let tested = targets.len();
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(45))
        .user_agent(user_agent())
        .build()
        .map_err(|err| format!("创建 HTTP 客户端失败：{err}"))?;

    let semaphore = Arc::new(Semaphore::new(4));
    let mut tasks = Vec::new();
    for target in targets {
        let client = client.clone();
        let semaphore = semaphore.clone();
        tasks.push(tokio::spawn(async move {
            let _permit = semaphore.acquire().await.ok();
            let row = probe_one(&client, &target).await;
            (target.provider, target.model, row)
        }));
    }

    let mut rows = Vec::new();
    for task in tasks {
        if let Ok((provider, model, (verdict, status, detail))) = task.await {
            rows.push(AuditRow {
                provider,
                model,
                verdict: verdict.to_string(),
                http: status.map(|code| code.as_u16()),
                detail,
            });
        }
    }

    let mut broken: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    let mut ok = 0usize;
    let mut skipped = 0usize;
    for row in &rows {
        match row.verdict.as_str() {
            "ok" => ok += 1,
            "unauthorized" | "forbidden" | "not_found" => {
                broken
                    .entry(row.provider.clone())
                    .or_default()
                    .push(row.model.clone());
            }
            _ => skipped += 1,
        }
        let status = match row.verdict.as_str() {
            "ok" => "ok",
            "unauthorized" | "forbidden" | "not_found" => "unavailable",
            _ => "unknown",
        };
        let _ = crate::scoring::record_model_status(
            &row.provider,
            &row.model,
            status,
            row.detail.as_deref(),
        );
    }

    let mut disabled = Vec::new();
    if disable_broken {
        for (provider, models) in &broken {
            let ids: Vec<String> = models.clone();
            if crate::provider::disable_models(config_path, provider, &ids).is_ok() {
                for model in models {
                    disabled.push(format!("{provider}/{model}"));
                }
            }
        }
    }

    Ok(AuditReport {
        tested,
        ok,
        disabled,
        skipped,
        rows,
    })
}

async fn probe_one(
    client: &reqwest::Client,
    target: &Target,
) -> (&'static str, Option<reqwest::StatusCode>, Option<String>) {
    let endpoint = format!("{}/chat/completions", target.base_url);
    let mut body = json!({
        "model": target.model,
        "messages": [{ "role": "user", "content": "ping" }],
        "max_tokens": 16,
        "stream": false,
    });
    apply_nous_request_tags(&endpoint, &mut body);
    let mut request = client.post(&endpoint).json(&body);
    request = match target.auth_style.as_str() {
        "anthropic" => {
            let request = request.header("anthropic-version", "2023-06-01");
            match &target.key {
                Some(key) => request.header("x-api-key", key),
                None => request,
            }
        }
        "google" => match &target.key {
            Some(key) => request.header("x-goog-api-key", key),
            None => request,
        },
        _ => match &target.key {
            Some(key) => request.bearer_auth(key),
            None => request,
        },
    };
    request = with_session(request, &endpoint, None);

    match request.send().await {
        Ok(response) => {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            if status.is_success() {
                ("ok", Some(status), None)
            } else {
                let (verdict, detail) = classify(status.as_u16(), &body);
                (verdict, Some(status), detail)
            }
        }
        Err(err) => ("network", None, Some(truncate(&err.to_string(), 160))),
    }
}

#[cfg(test)]
mod tests {
    use super::classify;

    #[test]
    fn classifies_permanent_failures() {
        assert_eq!(classify(401, "invalid token").0, "unauthorized");
        assert_eq!(classify(404, "model not found").0, "not_found");
        assert_eq!(classify(410, "gone").0, "not_found");
        assert_eq!(classify(400, "model is no longer available").0, "not_found");
        assert_eq!(
            classify(403, "This model is not available in your region").0,
            "forbidden"
        );
    }

    #[test]
    fn classifies_transient_failures() {
        assert_eq!(classify(429, "rate limit").0, "rate_limited");
        assert_eq!(
            classify(403, "Model is at capacity; please retry later").0,
            "rate_limited"
        );
        assert_eq!(classify(502, "bad gateway").0, "server");
        assert_eq!(classify(200, "").0, "ok");
    }

    /// Audit the live config and disable permanently broken models.
    /// Run: cargo test -p relay-core audit_live_config -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn audit_live_config() {
        let home = std::env::var("HOME").unwrap_or_default();
        let path = std::path::PathBuf::from(format!("{home}/.config/opencode/opencode.jsonc"));
        let only = std::env::var("RELAY_AUDIT_PROVIDER").ok();
        let report = super::audit_models(&path, only.as_deref(), true)
            .await
            .expect("audit");
        println!(
            "tested={} ok={} skipped={} disabled={}",
            report.tested,
            report.ok,
            report.skipped,
            report.disabled.len()
        );
        for item in &report.disabled {
            println!("disabled: {item}");
        }
        for row in report.rows.iter().filter(|row| row.verdict != "ok") {
            println!(
                "  {} {} -> {} {:?} {}",
                row.provider,
                row.model,
                row.verdict,
                row.http,
                row.detail.clone().unwrap_or_default()
            );
        }
    }
}
