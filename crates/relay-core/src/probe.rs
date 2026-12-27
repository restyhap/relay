use crate::agent_http::{apply_nous_request_tags, with_session};
use crate::secrets::{resolve_for_provider, Credential};
use crate::types::ModelInfo;
use jsonc_parser::parse_to_serde_value;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MAX_BODY: usize = 16 * 1024 * 1024;
const MAX_ERROR: usize = 420;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeResult {
    pub ok: bool,
    pub mode: String,
    pub endpoint: String,
    pub status: Option<u16>,
    pub latency_ms: u64,
    pub model_count: Option<usize>,
    pub sample: Vec<String>,
    /// Full model id list from `/models`. Kept out of API/cache payloads.
    #[serde(skip)]
    pub models: Vec<String>,
    /// Parsed context/price metadata. Kept out of API/cache payloads.
    #[serde(skip)]
    pub model_details: Vec<ModelInfo>,
    pub message: Option<String>,
    pub error: Option<String>,
    pub auth_source: String,
}

impl ProbeResult {
    fn fail(mode: &str, endpoint: &str, latency_ms: u64, error: impl Into<String>) -> Self {
        Self {
            ok: false,
            mode: mode.to_string(),
            endpoint: endpoint.to_string(),
            status: None,
            latency_ms,
            model_count: None,
            sample: Vec::new(),
            models: Vec::new(),
            model_details: Vec::new(),
            message: None,
            error: Some(error.into()),
            auth_source: "none".into(),
        }
    }
}

/// Probes a provider that already exists in an OpenCode config. `model`
/// overrides the auto-picked (first enabled) model — the diagnostics quick fix
/// uses it to test a key even when every model is disabled.
pub async fn probe_provider(
    config_path: &Path,
    provider_id: &str,
    mode: &str,
    model: Option<&str>,
) -> ProbeResult {
    let _guard = crate::probe_guard::acquire(config_path, provider_id).await;
    let detail = match provider_detail(config_path, provider_id) {
        Ok(detail) => detail,
        Err(err) => return ProbeResult::fail(mode, "", 0, err),
    };
    let credential = resolve_for_provider(config_path, provider_id);
    let (secret, source) = match &credential {
        Credential {
            secret: Some(secret),
            source,
            ..
        } => (Some(secret.clone()), source.as_str().to_string()),
        Credential {
            secret: None,
            source,
            detail: reason,
        } => {
            if reason.is_some() && source.as_str() != "none" {
                return ProbeResult::fail(
                    mode,
                    &detail.base_url,
                    0,
                    reason.clone().unwrap_or_else(|| "凭证不可用".into()),
                );
            }
            (None, source.as_str().to_string())
        }
    };

    let target = ProbeTarget {
        base_url: detail.base_url,
        auth_style: detail.auth_style,
        model: model
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or(detail.model),
        api_key: secret,
        auth_source: source,
    };
    probe_target(&target, mode).await
}

/// Probes an unsaved preset/draft. The API key (if any) is passed in memory only.
pub async fn probe_draft(
    base_url: &str,
    auth_style: &str,
    model: Option<&str>,
    api_key: Option<&str>,
    env_ref: Option<&str>,
    mode: &str,
) -> ProbeResult {
    let mut key = api_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut source = if key.is_some() { "input" } else { "none" }.to_string();
    let normalized_base = normalize_base_url(base_url);
    if normalized_base.is_empty() {
        return ProbeResult::fail(mode, "", 0, "Base URL 为空");
    }

    if key.is_none() {
        if let Some(name) = env_ref.map(str::trim).filter(|s| !s.is_empty()) {
            if let Ok(value) = std::env::var(name) {
                if !value.trim().is_empty() {
                    key = Some(value);
                    source = format!("env:{name}");
                }
            }
        }
    }

    let target = ProbeTarget {
        base_url: normalized_base,
        auth_style: auth_style.to_string(),
        model: model.map(str::to_string).filter(|s| !s.is_empty()),
        api_key: key,
        auth_source: source,
    };
    probe_target(&target, mode).await
}

struct ProbeTarget {
    base_url: String,
    auth_style: String,
    model: Option<String>,
    api_key: Option<String>,
    auth_source: String,
}

struct ProviderDetail {
    base_url: String,
    auth_style: String,
    model: Option<String>,
}

fn provider_detail(config_path: &Path, provider_id: &str) -> Result<ProviderDetail, String> {
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("解析配置失败：{err}"))?;
    let obj = root.as_object().ok_or("配置根节点不是对象")?;
    let providers = obj
        .get("providers")
        .or_else(|| obj.get("provider"))
        .and_then(Value::as_object)
        .ok_or("配置中没有 providers")?;
    let provider = providers
        .get(provider_id)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("找不到 provider `{provider_id}`"))?;

    let container = provider
        .get("settings")
        .or_else(|| provider.get("options"))
        .and_then(Value::as_object);
    let base_url = container
        .and_then(|c| c.get("baseURL").or_else(|| c.get("baseUrl")))
        .and_then(Value::as_str)
        .ok_or("该 provider 没有 settings.baseURL，无法探测")?
        .trim_end_matches('/')
        .to_string();
    let package = provider
        .get("package")
        .or_else(|| provider.get("npm"))
        .and_then(Value::as_str);

    let model = provider
        .get("models")
        .and_then(Value::as_object)
        .and_then(|models| {
            models.iter().find_map(|(key, value)| {
                let obj = value.as_object()?;
                if obj
                    .get("disabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    return None;
                }
                Some(
                    obj.get("modelID")
                        .and_then(Value::as_str)
                        .unwrap_or(key)
                        .to_string(),
                )
            })
        });

    Ok(ProviderDetail {
        auth_style: infer_auth_style(&base_url, package).to_string(),
        base_url,
        model,
    })
}

/// Base URL + auth style for an existing provider (used by catalog sync).
pub fn provider_endpoint(
    config_path: &Path,
    provider_id: &str,
) -> Result<(String, String), String> {
    let detail = provider_detail(config_path, provider_id)?;
    Ok((detail.base_url, detail.auth_style))
}

fn infer_auth_style(base_url: &str, package: Option<&str>) -> &'static str {
    let package = package.unwrap_or_default().to_ascii_lowercase();
    let base = base_url.to_ascii_lowercase();
    if package.contains("anthropic") || base.contains("anthropic") {
        "anthropic"
    } else if package.contains("google") || base.contains("googleapis") {
        "google"
    } else if (base.contains("127.0.0.1") || base.contains("localhost")) && !base.contains("4000") {
        "none"
    } else {
        "openai"
    }
}

async fn probe_target(target: &ProbeTarget, mode: &str) -> ProbeResult {
    let started = Instant::now();
    let client = match http_client() {
        Ok(client) => client,
        Err(err) => return ProbeResult::fail(mode, "", 0, format!("创建 HTTP 客户端失败：{err}")),
    };
    let base = target.base_url.trim_end_matches('/');
    let key = target.api_key.as_deref().filter(|s| !s.is_empty());

    if mode == "chat" {
        probe_chat(&client, target, base, key, started).await
    } else {
        probe_models(&client, target, base, key, started).await
    }
}

fn http_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(25))
        .user_agent(concat!("relay/", env!("CARGO_PKG_VERSION")))
        .build()
}

/// 单次同步最多翻页数，防止上游分页字段错误导致死循环。
const MAX_MODEL_PAGES: usize = 20;

/// Cloudflare Workers AI OpenAI-compatible base URL .../accounts/<id>/ai/v1
/// does not support GET /models. Its native model catalog is /ai/models/search.
fn cloudflare_model_search_url(base: &str) -> Option<String> {
    let root = base.trim_end_matches('/').strip_suffix("/ai/v1")?;
    if !root.contains("/accounts/") {
        return None;
    }
    Some(format!("{root}/ai/models/search"))
}

fn extract_cloudflare_models(value: &Value) -> Vec<ModelInfo> {
    let items = value
        .get("result")
        .and_then(|result| {
            result.as_array().or_else(|| {
                result
                    .get("models")
                    .and_then(Value::as_array)
            })
        })
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for item in items {
        let Some(id) = item
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| item.get("id").and_then(Value::as_str))
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        out.push(ModelInfo {
            id: id.to_string(),
            name: item
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string),
            tools: item
                .get("task")
                .and_then(|task| task.get("name").or_else(|| task.get("id")))
                .and_then(Value::as_str)
                .map(|task| {
                    let lower = task.to_lowercase();
                    lower.contains("text generation") || lower.contains("chat")
                }),
            ..Default::default()
        });
    }
    out
}

async fn fetch_cloudflare_models(
    client: &reqwest::Client,
    search_url: &str,
    auth_style: &str,
    key: Option<&str>,
) -> Result<Vec<ModelInfo>, String> {
    let mut all: Vec<ModelInfo> = Vec::new();
    let mut page = 1usize;
    loop {
        if page > MAX_MODEL_PAGES * 5 {
            return Err("Cloudflare 模型目录超过页数上限，已停止读取".into());
        }
        let endpoint = with_query(
            search_url,
            &[("page", &page.to_string()), ("per_page", "100")],
        );
        let request = apply_auth(client.get(&endpoint), auth_style, key);
        let request = with_session(request, &endpoint, None);
        let response = request
            .send()
            .await
            .map_err(|err| format!("请求失败：{err}"))?;
        let status = response.status();
        let body = read_body(response).await;
        let parsed: Option<Value> = if body.truncated {
            None
        } else {
            serde_json::from_str(&body.text).ok()
        };
        if body.truncated {
            return Err(response_too_large());
        }
        let success = parsed
            .as_ref()
            .and_then(|value| value.get("success"))
            .and_then(Value::as_bool);
        if !status.is_success() || success == Some(false) {
            let message = parsed
                .as_ref()
                .and_then(|value| value.get("errors"))
                .map(|errors| errors.to_string())
                .unwrap_or_else(|| error_text(parsed.as_ref(), &body.text));
            return Err(redact(&message, key));
        }
        let Some(value) = parsed.as_ref() else {
            return Err(format!(
                "Cloudflare 模型目录响应不是有效 JSON（HTTP {status}）"
            ));
        };
        let page_models = extract_cloudflare_models(value);
        if page == 1 && page_models.is_empty() {
            return Err(describe_empty_models(Some(value), &body));
        }
        let count = page_models.len();
        all.extend(page_models);
        let info = value.get("result_info");
        let total = info
            .and_then(|info| info.get("total_count"))
            .and_then(Value::as_u64);
        let per_page = info
            .and_then(|info| info.get("per_page"))
            .and_then(Value::as_u64)
            .unwrap_or(100);
        if count == 0
            || total.is_some_and(|total| all.len() as u64 >= total)
            || (total.is_none() && count < per_page as usize)
        {
            break;
        }
        page += 1;
    }
    all.sort_by(|a, b| a.id.cmp(&b.id));
    all.dedup_by(|a, b| a.id == b.id);
    Ok(all)
}

/// Fetch model ids without building a full probe report (used by catalog sync).
///
/// 支持三种分页：Google `nextPageToken`、通用 `next_page_token`、Anthropic
/// `has_more` + `last_id`。分页失败或超过上限时直接报错，不返回被截断的
/// 半份列表——否则第二页之后的模型会被误判为“已下架”。
pub async fn fetch_models(
    base_url: &str,
    auth_style: &str,
    key: Option<&str>,
) -> Result<Vec<ModelInfo>, String> {
    let client = http_client().map_err(|err| format!("创建 HTTP 客户端失败：{err}"))?;
    let base = normalize_base_url(base_url);
    if base.is_empty() {
        return Err("Base URL 为空".into());
    }
    if let Some(search_url) = cloudflare_model_search_url(&base) {
        return fetch_cloudflare_models(&client, &search_url, auth_style, key).await;
    }
    let mut next_url = Some(format!("{base}/models"));
    let mut all: Vec<ModelInfo> = Vec::new();
    let mut page = 0usize;
    while let Some(endpoint) = next_url.take() {
        page += 1;
        if page > MAX_MODEL_PAGES {
            return Err(format!(
                "模型列表超过 {MAX_MODEL_PAGES} 页，已停止读取（分页字段可能异常）"
            ));
        }
        let request = apply_auth(client.get(&endpoint), auth_style, key);
        let request = with_session(request, &endpoint, None);
        let response = request
            .send()
            .await
            .map_err(|err| format!("请求失败：{err}"))?;
        let status = response.status();
        let body = read_body(response).await;
        let parsed: Option<Value> = if body.truncated {
            None
        } else {
            serde_json::from_str(&body.text).ok()
        };
        if !status.is_success() {
            return Err(redact(&error_text(parsed.as_ref(), &body.text), key));
        }
        if body.truncated {
            return Err(response_too_large());
        }
        let page_models = parsed
            .as_ref()
            .map(|value| extract_model_infos(auth_style, value))
            .unwrap_or_default();
        if page == 1 && page_models.is_empty() {
            return Err(describe_empty_models(parsed.as_ref(), &body));
        }
        all.extend(page_models);
        next_url = parsed
            .as_ref()
            .and_then(|value| next_page_url(&base, &endpoint, auth_style, value));
    }
    all.sort_by(|a, b| a.id.cmp(&b.id));
    all.dedup_by(|a, b| a.id == b.id);
    Ok(all)
}

/// 根据当前页响应计算下一页 URL；没有分页或已是最后一页返回 None。
fn next_page_url(
    base: &str,
    endpoint: &str,
    auth_style: &str,
    value: &Value,
) -> Option<String> {
    let has_more = value.get("has_more").and_then(Value::as_bool);
    if has_more == Some(false) {
        return None;
    }
    let text = |names: &[&str]| -> Option<String> {
        names
            .iter()
            .find_map(|name| value.get(*name).and_then(Value::as_str))
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(str::to_string)
    };
    if auth_style == "google" {
        if let Some(token) = text(&["nextPageToken", "next_page_token"]) {
            return Some(with_query(endpoint, &[("pageToken", &token)]));
        }
    }
    if let Some(token) = text(&["next_page_token", "nextPageToken", "next"]) {
        // `next` 也可能是完整 URL，优先按 URL 处理。
        if token.starts_with("http://") || token.starts_with("https://") {
            if token.starts_with(base) {
                return Some(token);
            }
        }
        if !token.contains("://") {
            return Some(with_query(endpoint, &[("page_token", &token)]));
        }
    }
    if let Some(token) = text(&["next"]) {
        if token.starts_with("http://") || token.starts_with("https://") {
            if token.starts_with(base) {
                return Some(token);
            }
        }
    }
    if has_more == Some(true) {
        // Anthropic: `has_more` + `last_id` → `after_id`。
        if let Some(last_id) = text(&["last_id", "lastId"]) {
            return Some(with_query(endpoint, &[("after_id", &last_id)]));
        }
    }
    None
}

fn with_query(endpoint: &str, pairs: &[(&str, &str)]) -> String {
    let mut url = endpoint.to_string();
    for (key, value) in pairs {
        let encoded = value
            .bytes()
            .map(|byte| match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (byte as char).to_string()
                }
                other => format!("%{other:02X}"),
            })
            .collect::<String>();
        url.push(if url.contains('?') { '&' } else { '?' });
        url.push_str(key);
        url.push('=');
        url.push_str(&encoded);
    }
    url
}

pub async fn fetch_model_ids(
    base_url: &str,
    auth_style: &str,
    key: Option<&str>,
) -> Result<Vec<String>, String> {
    Ok(fetch_models(base_url, auth_style, key)
        .await?
        .into_iter()
        .map(|model| model.id)
        .collect())
}

// ---------- free-model verification ----------

/// Result of probing one model with a real (tiny) completion request.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FreeModelCheck {
    pub model_id: String,
    /// ok | billed | dead | unknown | error
    pub status: String,
    /// Billed cost of the tiny probe call, in USD, as reported by the gateway.
    pub cost: Option<f64>,
    pub http_status: Option<u16>,
    pub latency_ms: u64,
    pub detail: Option<String>,
}

impl FreeModelCheck {
    /// Transient failures worth retrying: network errors, HTTP 429/5xx, or an
    /// upstream rate-limit reported inside a 200 SSE payload.
    fn is_retryable(&self) -> bool {
        let retryable_status = matches!(self.http_status, Some(429) | Some(500..=599));
        let message = self.detail.as_deref().unwrap_or_default().to_lowercase();
        let retryable_message = message.contains("429")
            || message.contains("rate limit")
            || message.contains("rate-limit")
            || message.contains("temporarily rate-limited")
            || message.contains("too many requests");
        self.status == "error" && (retryable_status || retryable_message)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FreeModelReport {
    pub provider_id: String,
    pub endpoint: String,
    pub auth_source: String,
    pub checked: usize,
    pub free: Vec<String>,
    pub billed: Vec<FreeModelCheck>,
    pub dead: Vec<FreeModelCheck>,
    /// Reachable, but the endpoint does not report a cost.
    pub unknown: Vec<FreeModelCheck>,
    pub errors: Vec<FreeModelCheck>,
    /// Model ids the caller may keep enabled (verified cost == 0).
    pub verified_free: Vec<String>,
    /// Config entries skipped because the latest `/models` did not list them.
    pub skipped: usize,
    pub duration_ms: u64,
}

const FREE_PROBE_MAX_TOKENS: u32 = 24;
const FREE_PROBE_PROMPT: &str = "Reply with exactly: OK";
/// Pause between per-model probes; free tiers are rate-limited per minute.
const FREE_PROBE_GAP_MS: u64 = 1_500;
/// Retry transient failures (429 / 5xx / network) with growing backoff.
const FREE_PROBE_RETRIES: u32 = 3;

/// Everything the free-model probe needs for one provider.
#[derive(Debug, Clone)]
pub(crate) struct FreeProbeTarget {
    pub base: String,
    pub auth_style: String,
    pub api_key: Option<String>,
    pub auth_source: String,
    /// (config key shown to the user, upstream model id sent to the gateway).
    pub models: Vec<(String, String)>,
}

/// Resolve endpoint + credentials + **all** models (with `modelID` aliases)
/// for the free-model probe. Disabled models are included on purpose: the
/// point is to discover free models before the user selects anything.
pub(crate) fn free_probe_target(
    config_path: &Path,
    provider_id: &str,
) -> Result<FreeProbeTarget, String> {
    let detail = provider_detail(config_path, provider_id)?;
    let credential = resolve_for_provider(config_path, provider_id);
    let (api_key, auth_source) = match &credential {
        Credential {
            secret: Some(secret),
            source,
            ..
        } => (Some(secret.clone()), source.as_str().to_string()),
        _ => (None, "none".to_string()),
    };
    let base = normalize_base_url(&detail.base_url);
    if base.is_empty() {
        return Err("Base URL 为空".into());
    }
    let models = config_all_models(config_path, provider_id)?;
    if models.is_empty() {
        return Err("该厂商还没有模型，请先同步或测试模型".into());
    }
    Ok(FreeProbeTarget {
        base,
        auth_style: detail.auth_style,
        api_key,
        auth_source,
        models,
    })
}

/// Verify that the models of one provider are actually free by sending
/// a tiny real completion per model and reading the gateway-reported usage
/// cost. Streaming is used because several gateways (e.g. reasoning models
/// behind Cline) return empty bodies for non-streamed calls; the final SSE
/// chunk carries the `usage.cost`. Sequential with spacing + retries; the
/// background variant in `free_check` adds concurrency, events and auto-apply.
pub async fn verify_free_models(
    config_path: &Path,
    provider_id: &str,
) -> Result<FreeModelReport, String> {
    let _guard = crate::probe_guard::acquire(config_path, provider_id).await;
    let target = free_probe_target(config_path, provider_id)?;
    let started = Instant::now();
    // Free models are slow (reasoning) and rate-limited per minute; use a
    // longer timeout than the generic probe client.
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(75))
        .user_agent(concat!("relay/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|err| format!("创建 HTTP 客户端失败：{err}"))?;
    let mut checks = Vec::new();
    for (index, (model_key, upstream)) in target.models.iter().enumerate() {
        if index > 0 {
            tokio::time::sleep(Duration::from_millis(FREE_PROBE_GAP_MS)).await;
        }
        let check = probe_model_cost(
            &client,
            &target.base,
            &target.auth_style,
            target.api_key.as_deref(),
            model_key,
            upstream,
        )
        .await;
        checks.push(check);
    }

    let mut report = FreeModelReport {
        provider_id: provider_id.to_string(),
        endpoint: format!("{}/chat/completions", target.base),
        auth_source: target.auth_source,
        checked: checks.len(),
        free: Vec::new(),
        billed: Vec::new(),
        dead: Vec::new(),
        unknown: Vec::new(),
        errors: Vec::new(),
        verified_free: Vec::new(),
        skipped: 0,
        duration_ms: started.elapsed().as_millis() as u64,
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
    Ok(report)
}

/// Every model of one provider (enabled or disabled), as
/// `(config key, upstream id)` pairs so `modelID` aliases hit the right model.
pub(crate) fn config_all_models(
    config_path: &Path,
    provider_id: &str,
) -> Result<Vec<(String, String)>, String> {
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let models = root
        .get("providers")
        .or_else(|| root.get("provider"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(provider_id))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_object)
        .ok_or_else(|| format!("厂商 `{provider_id}` 没有 models 块"))?;
    Ok(models
        .iter()
        .map(|(id, value)| {
            let upstream = value
                .get("modelID")
                .and_then(Value::as_str)
                .unwrap_or(id)
                .to_string();
            (id.clone(), upstream)
        })
        .collect())
}

/// 每个模型的配置键、上游 id 以及当前是否禁用；真实可用性验证只调用启用模型。
pub(crate) fn config_models_with_state(
    config_path: &Path,
    provider_id: &str,
) -> Result<Vec<(String, String, bool)>, String> {
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let Some(models) = root
        .get("providers")
        .or_else(|| root.get("provider"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(provider_id))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_object)
    else {
        return Ok(Vec::new());
    };
    Ok(models
        .iter()
        .map(|(id, value)| {
            let upstream = value
                .get("modelID")
                .and_then(Value::as_str)
                .unwrap_or(id)
                .to_string();
            let disabled = value
                .get("disabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            (id.clone(), upstream, disabled)
        })
        .collect())
}

/// Send a tiny streaming completion for one model and classify the result:
/// gateway-reported cost 0 → `ok`, cost > 0 → `billed`, model unavailable →
/// `dead`, anything else → `error`. Transient failures (429 / 5xx / network /
/// upstream rate-limit inside the SSE payload) are retried with backoff so a
/// burst of probes does not make every model look failed.
pub(crate) async fn probe_model_cost(
    client: &reqwest::Client,
    base: &str,
    auth_style: &str,
    key: Option<&str>,
    model_key: &str,
    upstream: &str,
) -> FreeModelCheck {
    let mut check = probe_model_cost_once(client, base, auth_style, key, model_key, upstream).await;
    let mut attempts = 1usize;
    while check.is_retryable() && attempts < FREE_PROBE_RETRIES as usize {
        attempts += 1;
        tokio::time::sleep(Duration::from_millis(2_000 * attempts as u64)).await;
        check = probe_model_cost_once(client, base, auth_style, key, model_key, upstream).await;
    }
    if check.is_retryable() && attempts > 1 {
        // Still transient after all retries: tell the user it is rate limiting,
        // not a broken model.
        check.detail = Some(format!(
            "{}（已重试 {} 次，稍后可再测）",
            check.detail.unwrap_or_default(),
            attempts - 1
        ));
    }
    check
}

async fn probe_model_cost_once(
    client: &reqwest::Client,
    base: &str,
    auth_style: &str,
    key: Option<&str>,
    model_key: &str,
    upstream: &str,
) -> FreeModelCheck {
    let started = Instant::now();
    let endpoint = format!("{base}/chat/completions");
    let mut body = json!({
        "model": upstream,
        "stream": true,
        "stream_options": { "include_usage": true },
        "max_tokens": FREE_PROBE_MAX_TOKENS,
        "messages": [{ "role": "user", "content": FREE_PROBE_PROMPT }],
    });
    apply_nous_request_tags(&endpoint, &mut body);
    let request = apply_auth(client.post(&endpoint).json(&body), auth_style, key);
    let request = with_session(request, &endpoint, None);

    let response = match request.send().await {
        Ok(response) => response,
        Err(err) => {
            return FreeModelCheck {
                model_id: model_key.to_string(),
                status: "error".into(),
                cost: None,
                http_status: None,
                latency_ms: started.elapsed().as_millis() as u64,
                detail: Some(redact(&format!("请求失败：{err}"), key)),
            }
        }
    };
    let status = response.status();
    let latency = started.elapsed().as_millis() as u64;
    let text = read_body(response).await;

    if !status.is_success() {
        let parsed: Option<Value> = serde_json::from_str(&text.text).ok();
        let message = error_text(parsed.as_ref(), &text.text);
        let dead = message.contains("not found")
            || message.contains("not supported")
            || message.contains("does not exist")
            || message.contains("invalid model")
            || message.contains("unknown model")
            || status.as_u16() == 404;
        return FreeModelCheck {
            model_id: model_key.to_string(),
            status: if dead { "dead".into() } else { "error".into() },
            cost: None,
            http_status: Some(status.as_u16()),
            latency_ms: latency,
            detail: Some(redact(&message, key)),
        };
    }

    // Parse the streamed SSE text for the final usage object.
    let usage = extract_stream_usage(&text.text);
    let cost = usage.as_ref().and_then(|usage| as_f64(usage.get("cost")));
    match cost {
        Some(cost_value) if cost_value <= 0.0 => FreeModelCheck {
            model_id: model_key.to_string(),
            status: "ok".into(),
            cost: Some(cost_value),
            http_status: Some(status.as_u16()),
            latency_ms: latency,
            detail: usage
                .map(|usage| format!("tokens {}", as_u64(usage.get("total_tokens")).unwrap_or(0))),
        },
        Some(cost_value) => FreeModelCheck {
            model_id: model_key.to_string(),
            status: "billed".into(),
            cost: Some(cost_value),
            http_status: Some(status.as_u16()),
            latency_ms: latency,
            detail: usage
                .and_then(|usage| as_u64(usage.get("total_tokens")))
                .map(|tokens| format!("tokens {tokens}")),
        },
        None => {
            // A successful completion with usage but no `cost` field: many
            // OpenAI-compatible APIs (e.g. Agnes) do not report billing in the
            // response. The model is reachable; free/paid needs pricing data
            // or the AI review, so this is "unknown" rather than an error.
            if let Some(usage) = usage {
                let tokens = as_u64(usage.get("total_tokens")).unwrap_or(0);
                return FreeModelCheck {
                    model_id: model_key.to_string(),
                    status: "unknown".into(),
                    cost: None,
                    http_status: Some(status.as_u16()),
                    latency_ms: latency,
                    detail: Some(format!(
                        "tokens {tokens}（该端点未上报费用，需用价格数据或 AI 复核判定）"
                    )),
                };
            }
            // No usage object at all: either the model never responded or the
            // gateway does not report costs. Distinguish dead from error via
            // the error text.
            let parsed: Option<Value> = serde_json::from_str(&text.text).ok();
            let message = error_text(parsed.as_ref(), &text.text);
            let dead = message.contains("not supported")
                || message.contains("not found")
                || message.contains("empty response content");
            FreeModelCheck {
                model_id: model_key.to_string(),
                status: if dead { "dead".into() } else { "error".into() },
                cost: None,
                http_status: Some(status.as_u16()),
                latency_ms: latency,
                detail: if dead {
                    Some(message)
                } else {
                    Some(redact(&message, key))
                },
            }
        }
    }
}

/// Pull the last `usage` object out of an SSE stream of chat.completion.chunk
/// events. Falls back to treating the body as plain JSON (some gateways ignore
/// `stream: true`).
fn extract_stream_usage(body: &str) -> Option<Value> {
    let mut usage: Option<Value> = None;
    for line in body.lines() {
        let line = line.trim();
        let payload = if let Some(rest) = line.strip_prefix("data:") {
            rest.trim()
        } else if line.starts_with('{') {
            line
        } else {
            continue;
        };
        if payload == "[DONE]" {
            break;
        }
        let Ok(event) = serde_json::from_str::<Value>(payload) else {
            continue;
        };
        if let Some(usage_value) = event.get("usage") {
            if usage_value.is_object() {
                usage = Some(usage_value.clone());
            }
        }
    }
    usage
}

#[cfg(test)]
mod free_probe_tests {
    use super::*;

    #[test]
    fn extracts_usage_from_sse_stream() {
        let body = "data: {\"choices\":[]}\n\n\
data: {\"usage\":{\"prompt_tokens\":21,\"completion_tokens\":2,\"total_tokens\":23,\"cost\":0.00000158}}\n\n\
data: [DONE]\n";
        let usage = extract_stream_usage(body).unwrap();
        assert_eq!(as_f64(usage.get("cost")), Some(0.00000158));
        assert_eq!(as_u64(usage.get("total_tokens")), Some(23));
    }

    #[test]
    fn treats_plain_json_as_fallback() {
        let usage = extract_stream_usage("{\"usage\":{\"cost\":0}}").unwrap();
        assert_eq!(as_f64(usage.get("cost")), Some(0.0));
    }

    #[test]
    fn missing_usage_returns_none() {
        assert!(extract_stream_usage("data: {\"choices\":[]}\ndata: [DONE]\n").is_none());
    }
}

async fn probe_models(
    client: &reqwest::Client,
    target: &ProbeTarget,
    base: &str,
    key: Option<&str>,
    started: Instant,
) -> ProbeResult {
    let endpoint = format!("{base}/models");
    let mut request = client.get(&endpoint);
    request = apply_auth(request, &target.auth_style, key);
    request = with_session(request, &endpoint, None);

    let response = match request.send().await {
        Ok(response) => response,
        Err(err) => {
            return ProbeResult {
                ok: false,
                mode: "models".into(),
                endpoint,
                status: None,
                latency_ms: started.elapsed().as_millis() as u64,
                model_count: None,
                sample: Vec::new(),
                models: Vec::new(),
                model_details: Vec::new(),
                message: None,
                error: Some(redact(&format!("请求失败：{err}"), key)),
                auth_source: target.auth_source.clone(),
            }
        }
    };

    let status = response.status();
    let body = read_body(response).await;
    let latency = started.elapsed().as_millis() as u64;
    let parsed: Option<Value> = if body.truncated {
        None
    } else {
        serde_json::from_str(&body.text).ok()
    };
    let details = parsed
        .as_ref()
        .map(|value| extract_model_infos(&target.auth_style, value))
        .unwrap_or_default();
    let models: Vec<String> = details.iter().map(|model| model.id.clone()).collect();

    if !status.is_success() {
        return ProbeResult {
            ok: false,
            mode: "models".into(),
            endpoint,
            status: Some(status.as_u16()),
            latency_ms: latency,
            model_count: None,
            sample: Vec::new(),
            models: Vec::new(),
            model_details: Vec::new(),
            message: None,
            error: Some(redact(&error_text(parsed.as_ref(), &body.text), key)),
            auth_source: target.auth_source.clone(),
        };
    }

    let message = if models.is_empty() {
        Some(describe_empty_models(parsed.as_ref(), &body))
    } else {
        None
    };
    let sample = models.iter().take(12).cloned().collect();

    ProbeResult {
        ok: !models.is_empty(),
        mode: "models".into(),
        endpoint,
        status: Some(status.as_u16()),
        latency_ms: latency,
        model_count: Some(models.len()),
        sample,
        models,
        model_details: details,
        message,
        error: None,
        auth_source: target.auth_source.clone(),
    }
}

async fn probe_chat(
    client: &reqwest::Client,
    target: &ProbeTarget,
    base: &str,
    key: Option<&str>,
    started: Instant,
) -> ProbeResult {
    let Some(raw_model) = target.model.clone() else {
        return ProbeResult::fail("chat", "", 0, "该 provider 没有可用模型，先同步模型列表。");
    };
    let model = normalize_model(&target.auth_style, &raw_model);

    let (endpoint, mut body) = match target.auth_style.as_str() {
        "anthropic" => (
            format!("{base}/messages"),
            json!({
                "model": model,
                "max_tokens": 1,
                "messages": [{ "role": "user", "content": "ping" }]
            }),
        ),
        "google" => (
            format!("{base}/models/{model}:generateContent"),
            json!({
                "contents": [{ "parts": [{ "text": "ping" }] }],
                "generationConfig": { "maxOutputTokens": 1 }
            }),
        ),
        _ => (
            format!("{base}/chat/completions"),
            json!({
                "model": model,
                "messages": [{ "role": "user", "content": "ping" }],
                "max_tokens": 1,
                "stream": false
            }),
        ),
    };

    apply_nous_request_tags(&endpoint, &mut body);
    let mut request = client.post(&endpoint).json(&body);
    request = apply_auth(request, &target.auth_style, key);
    request = with_session(request, &endpoint, None);

    let response = match request.send().await {
        Ok(response) => response,
        Err(err) => {
            return ProbeResult {
                ok: false,
                mode: "chat".into(),
                endpoint,
                status: None,
                latency_ms: started.elapsed().as_millis() as u64,
                model_count: None,
                sample: Vec::new(),
                models: Vec::new(),
                model_details: Vec::new(),
                message: None,
                error: Some(redact(&format!("请求失败：{err}"), key)),
                auth_source: target.auth_source.clone(),
            }
        }
    };

    let status = response.status();
    let body = read_body(response).await;
    let latency = started.elapsed().as_millis() as u64;
    let parsed: Option<Value> = if body.truncated {
        None
    } else {
        serde_json::from_str(&body.text).ok()
    };

    if !status.is_success() {
        return ProbeResult {
            ok: false,
            mode: "chat".into(),
            endpoint,
            status: Some(status.as_u16()),
            latency_ms: latency,
            model_count: None,
            sample: Vec::new(),
            models: Vec::new(),
            model_details: Vec::new(),
            message: None,
            error: Some(redact(&error_text(parsed.as_ref(), &body.text), key)),
            auth_source: target.auth_source.clone(),
        };
    }

    let reply = parsed
        .as_ref()
        .and_then(|value| chat_text(&target.auth_style, value))
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());

    ProbeResult {
        ok: true,
        mode: "chat".into(),
        endpoint,
        status: Some(status.as_u16()),
        latency_ms: latency,
        model_count: None,
        sample: Vec::new(),
        models: Vec::new(),
        model_details: Vec::new(),
        message: reply.map(|text| truncate(&text, 120)),
        error: None,
        auth_source: target.auth_source.clone(),
    }
}

/// 真实可用性验证的单次判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UseOutcome {
    Usable,
    Unusable,
    Retryable,
    Inconclusive,
}

#[derive(Debug, Clone)]
pub(crate) struct UseAttempt {
    pub outcome: UseOutcome,
    pub http_status: Option<u16>,
    pub detail: Option<String>,
}

fn retest_transient_text(lower: &str) -> bool {
    [
        "rate limit",
        "too many requests",
        "capacity",
        "temporarily",
        "temporary",
        "concurrent",
        "overloaded",
        "try again",
        "timeout",
        "timed out",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn billing_quota_text(lower: &str) -> bool {
    [
        "quota",
        "insufficient",
        "credit",
        "balance",
        "billing",
        "payment",
        "subscription",
        "upgrade",
        "limit exceeded",
        "额度",
        "余额",
        "欠费",
        "充值",
        "套餐",
        "订阅",
        "升级",
        "付费",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// 400/402/403 的额度/计费拒绝：模型并非失效，应标注为收费模型。
pub(crate) fn is_billing_quota_error(status: Option<u16>, detail: Option<&str>) -> bool {
    if status == Some(402) {
        return true;
    }
    if !matches!(status, Some(400 | 403)) {
        return false;
    }
    detail
        .map(|text| billing_quota_text(&text.to_lowercase()))
        .unwrap_or(false)
}

fn retest_model_missing_text(lower: &str) -> bool {
    [
        "model not found",
        "model_not_found",
        "no such model",
        "unknown model",
        "invalid model",
        "does not exist",
        "not found",
        "not available",
        "unavailable",
        "no longer available",
        "deprecated",
        "decommissioned",
        "disabled",
        "not supported",
        "unsupported model",
        "does not support",
        "not enabled",
        "no endpoints found",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn classify_retest_error(status: u16, message: &str) -> UseOutcome {
    let lower = message.to_lowercase();
    let transient = retest_transient_text(&lower);
    let missing = retest_model_missing_text(&lower);
    let billing_quota = billing_quota_text(&lower);
    if matches!(status, 400 | 402 | 403) && (billing_quota || status == 402) {
        return UseOutcome::Inconclusive;
    }
    match status {
        401 => UseOutcome::Unusable,
        402 => UseOutcome::Inconclusive,
        403 => {
            if transient {
                UseOutcome::Retryable
            } else {
                UseOutcome::Unusable
            }
        }
        404 | 410 => {
            if transient {
                UseOutcome::Retryable
            } else {
                UseOutcome::Unusable
            }
        }
        408 | 409 | 425 | 429 => UseOutcome::Retryable,
        400 | 422 => {
            if transient {
                UseOutcome::Retryable
            } else if missing {
                UseOutcome::Unusable
            } else {
                UseOutcome::Inconclusive
            }
        }
        500..=599 => UseOutcome::Retryable,
        _ => {
            if transient {
                UseOutcome::Retryable
            } else if missing {
                UseOutcome::Unusable
            } else {
                UseOutcome::Inconclusive
            }
        }
    }
}

fn valid_chat_envelope(style: &str, value: &Value) -> bool {
    match style {
        "anthropic" => {
            let content_non_empty = value
                .get("content")
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty());
            let type_ok = value
                .get("type")
                .and_then(Value::as_str)
                .map_or(true, |kind| kind == "message");
            content_non_empty && type_ok
        }
        "google" => value
            .get("candidates")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty()),
        _ => value
            .get("choices")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty()),
    }
}

/// 根据 HTTP 状态码与响应体判断一次真实调用是否成功。
/// 仅明确成功/明确失败给结论；临时错误交给上层重试，无法确认的错误记为未判定。
pub(crate) fn classify_chat_attempt(
    style: &str,
    status: u16,
    body: &str,
    secret: Option<&str>,
) -> (UseOutcome, Option<String>) {
    let parsed = serde_json::from_str::<Value>(body).ok();
    if (200..300).contains(&status) {
        let Some(value) = parsed.as_ref() else {
            return (
                UseOutcome::Retryable,
                Some(format!("HTTP {status} 但响应不是有效 JSON")),
            );
        };
        let has_error = value.get("error").is_some_and(|error| {
            !error.is_null() && error.as_str().map_or(true, |text| !text.trim().is_empty())
        });
        if has_error {
            let raw = error_text(Some(value), body);
            let cleaned = redact(&raw, secret);
            let message = if cleaned.trim().is_empty() {
                format!("HTTP {status}")
            } else {
                cleaned
            };
            let lower = message.to_lowercase();
            let outcome = if retest_transient_text(&lower) {
                UseOutcome::Retryable
            } else if retest_model_missing_text(&lower) {
                UseOutcome::Unusable
            } else {
                UseOutcome::Inconclusive
            };
            return (outcome, Some(message));
        }
        if !valid_chat_envelope(style, value) {
            return (
                UseOutcome::Retryable,
                Some(format!("HTTP {status} 但响应不是有效对话结果")),
            );
        }
        return (UseOutcome::Usable, None);
    }
    let raw = error_text(parsed.as_ref(), body);
    let cleaned = redact(&raw, secret);
    let message = if cleaned.trim().is_empty() {
        format!("HTTP {status}")
    } else {
        cleaned
    };
    (classify_retest_error(status, &message), Some(message))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeKind {
    Chat,
    Image,
    Video,
}

/// 不同模型场景选择不同请求线路：聊天、图片生成、视频生成。
fn infer_probe_kind(auth_style: &str, upstream: &str) -> ProbeKind {
    if auth_style == "anthropic" || auth_style == "google" {
        return ProbeKind::Chat;
    }
    let id = upstream.to_lowercase();
    if [
        "video",
        "veo",
        "sora",
        "kling",
        "hailuo",
        "seedance",
        "runway",
        "pixverse",
        "luma",
        "wan2",
    ]
    .iter()
    .any(|marker| id.contains(marker))
    {
        return ProbeKind::Video;
    }
    if [
        "image",
        "imagen",
        "dall-e",
        "gpt-image",
        "flux",
        "midjourney",
        "seedream",
        "stable-diffusion",
        "sdxl",
        "kolors",
        "recraft",
        "ideogram",
    ]
    .iter()
    .any(|marker| id.contains(marker))
    {
        return ProbeKind::Image;
    }
    ProbeKind::Chat
}

fn probe_endpoint_for(base: &str, auth_style: &str, kind: ProbeKind, model: &str) -> String {
    match (auth_style, kind) {
        ("anthropic", _) => format!("{base}/messages"),
        ("google", _) => format!("{base}/models/{model}:generateContent"),
        (_, ProbeKind::Image) => format!("{base}/images/generations"),
        (_, ProbeKind::Video) => format!("{base}/videos"),
        _ => format!("{base}/chat/completions"),
    }
}

fn probe_body_for(auth_style: &str, kind: ProbeKind, model: &str) -> Value {
    let prompt = "Reply with exactly: OK";
    match (auth_style, kind) {
        ("anthropic", _) => json!({
            "model": model,
            "max_tokens": 16,
            "messages": [{ "role": "user", "content": prompt }]
        }),
        ("google", _) => json!({
            "contents": [{ "parts": [{ "text": prompt }] }],
            "generationConfig": { "maxOutputTokens": 16 }
        }),
        (_, ProbeKind::Image) => json!({
            "model": model,
            "prompt": "A small white square on a plain background",
            "n": 1,
            "size": "1024x1024"
        }),
        (_, ProbeKind::Video) => {
            let mut body = json!({
                "model": model,
                "prompt": "A short clip of a white square on a plain background"
            });
            // Agnes Video API requires mode; common optional fields keep the
            // tiny probe valid across agnes-video-2.5 / 3.0 variants.
            if model.to_lowercase().contains("agnes-video") {
                if let Some(object) = body.as_object_mut() {
                    object.insert("mode".into(), json!("text"));
                    object.insert("seconds".into(), json!("5"));
                    object.insert("size".into(), json!("720P"));
                    object.insert("aspect_ratio".into(), json!("16:9"));
                }
            }
            body
        }
        _ => json!({
            "model": model,
            "messages": [{ "role": "user", "content": prompt }],
            "max_tokens": 16,
            "stream": false
        }),
    }
}

fn extract_generation_endpoint_hint(body: &str, current_kind: ProbeKind) -> Option<String> {
    let mut hints: Vec<String> = Vec::new();
    let bytes = body.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = body[from..].find("/v1/") {
        let start = from + rel;
        let mut end = start;
        while end < bytes.len() {
            let ch = bytes[end] as char;
            if ch.is_ascii_alphanumeric() || matches!(ch, '/' | '_' | '-' | '.') {
                end += 1;
            } else {
                break;
            }
        }
        let hint = body[start..end].trim_end_matches(['.', ',']).to_string();
        if !hint.is_empty() && !hints.contains(&hint) {
            hints.push(hint);
        }
        from = end.max(from + 4);
    }
    let want = match current_kind {
        ProbeKind::Video => Some("video"),
        ProbeKind::Image => Some("image"),
        ProbeKind::Chat => None,
    };
    if let Some(marker) = want {
        if let Some(hit) = hints.iter().find(|hint| hint.contains(marker)) {
            return Some(hit.clone());
        }
    }
    hints.into_iter().find(|hint| {
        hint.contains("video")
            || hint.contains("image")
            || hint.contains("generations")
            || hint.contains("systemone")
    })
}

fn resolve_endpoint_from_hint(base: &str, hint: &str) -> String {
    if hint.starts_with("http://") || hint.starts_with("https://") {
        return hint.to_string();
    }
    let base = base.trim_end_matches('/');
    if let Some(root) = base.strip_suffix("/v1") {
        if hint.starts_with("/v1/") {
            return format!("{root}{hint}");
        }
    }
    if hint.starts_with('/') {
        format!("{base}{hint}")
    } else {
        format!("{base}/{hint}")
    }
}

fn kind_from_hint(hint: &str, fallback: ProbeKind) -> ProbeKind {
    let lower = hint.to_lowercase();
    if lower.contains("video") {
        ProbeKind::Video
    } else if lower.contains("image") {
        ProbeKind::Image
    } else {
        fallback
    }
}

fn classify_generation_attempt(
    kind: ProbeKind,
    status: u16,
    body: &str,
    secret: Option<&str>,
) -> (UseOutcome, Option<String>) {
    if (200..300).contains(&status) {
        let parsed = serde_json::from_str::<Value>(body).ok();
        let has_error = parsed.as_ref().is_some_and(|value| {
            value.get("error").is_some_and(|error| {
                !error.is_null() && error.as_str().map_or(true, |text| !text.trim().is_empty())
            })
        });
        if has_error {
            return classify_chat_attempt("openai", status, body, secret);
        }
        let _ = kind;
        return (UseOutcome::Usable, None);
    }
    classify_chat_attempt("openai", status, body, secret)
}

/// 向单个模型发送一次极小的真实请求；图片/视频模型自动切换专用端点，
/// 并在 400/404/405 响应含 `/v1/...` 提示时按提示端点修正后重试一次。
pub(crate) async fn probe_model_use_once(
    client: &reqwest::Client,
    base: &str,
    auth_style: &str,
    key: Option<&str>,
    upstream: &str,
) -> UseAttempt {
    let key = key.filter(|value| !value.is_empty());
    let model = normalize_model(auth_style, upstream);
    let mut kind = infer_probe_kind(auth_style, upstream);
    let mut endpoint = probe_endpoint_for(base, auth_style, kind, &model);
    for pass in 0..2 {
        let mut body = probe_body_for(auth_style, kind, &model);
        apply_nous_request_tags(&endpoint, &mut body);
        let mut request = client.post(&endpoint).json(&body);
        request = apply_auth(request, auth_style, key);
        request = with_session(request, &endpoint, None);
        let response = match request.send().await {
            Ok(response) => response,
            Err(err) => {
                return UseAttempt {
                    outcome: UseOutcome::Retryable,
                    http_status: None,
                    detail: Some(redact(&format!("请求失败：{err}"), key)),
                }
            }
        };
        let status = response.status().as_u16();
        let response_body = read_body(response).await;
        if response_body.truncated {
            return UseAttempt {
                outcome: UseOutcome::Retryable,
                http_status: Some(status),
                detail: Some("响应体过大，未读取完整内容".into()),
            };
        }
        let (outcome, detail) = match kind {
            ProbeKind::Chat => {
                classify_chat_attempt(auth_style, status, &response_body.text, key)
            }
            _ => classify_generation_attempt(kind, status, &response_body.text, key),
        };
        if pass == 0 && matches!(status, 400 | 404 | 405) {
            if let Some(hint) = extract_generation_endpoint_hint(&response_body.text, kind) {
                let next_endpoint = resolve_endpoint_from_hint(base, &hint);
                if next_endpoint != endpoint {
                    kind = kind_from_hint(&hint, kind);
                    endpoint = next_endpoint;
                    continue;
                }
            }
        }
        return UseAttempt {
            outcome,
            http_status: Some(status),
            detail,
        };
    }
    UseAttempt {
        outcome: UseOutcome::Inconclusive,
        http_status: None,
        detail: Some("端点修正重试失败".into()),
    }
}

fn apply_auth(
    request: reqwest::RequestBuilder,
    style: &str,
    key: Option<&str>,
) -> reqwest::RequestBuilder {
    match style {
        "anthropic" => {
            let request = request.header("anthropic-version", "2023-06-01");
            match key {
                Some(key) => request.header("x-api-key", key),
                None => request,
            }
        }
        "google" => match key {
            Some(key) => request.header("x-goog-api-key", key),
            None => request,
        },
        "none" => request,
        _ => match key {
            Some(key) => request.bearer_auth(key),
            None => request,
        },
    }
}

struct Body {
    text: String,
    bytes: usize,
    truncated: bool,
}

/// Read a response without letting a huge catalog exhaust memory. The limit is
/// intentionally generous: OpenRouter's `/models` payload is already ~1 MB and
/// used to be silently cut in half, which made valid JSON unparsable.
async fn read_body(mut response: reqwest::Response) -> Body {
    let mut data: Vec<u8> = Vec::new();
    let mut bytes = 0usize;
    let mut truncated = false;
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                bytes += chunk.len();
                if data.len() + chunk.len() > MAX_BODY {
                    let remaining = MAX_BODY.saturating_sub(data.len());
                    data.extend_from_slice(&chunk[..remaining.min(chunk.len())]);
                    truncated = true;
                    break;
                }
                data.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(err) => {
                return Body {
                    text: format!("读取响应失败：{err}"),
                    bytes,
                    truncated: false,
                }
            }
        }
    }
    Body {
        text: String::from_utf8_lossy(&data).to_string(),
        bytes,
        truncated,
    }
}

fn response_too_large() -> String {
    format!(
        "模型列表响应超过 {} MB，已停止读取。请确认该厂商是否返回了过大的目录。",
        MAX_BODY / 1024 / 1024
    )
}

fn describe_empty_models(parsed: Option<&Value>, body: &Body) -> String {
    if body.truncated {
        return response_too_large();
    }
    match parsed {
        None => format!(
            "接口返回成功，但响应不是有效 JSON（已读取 {} 字节）",
            body.bytes
        ),
        Some(Value::Array(items)) if items.is_empty() => "接口返回成功，但模型数组为空".to_string(),
        Some(Value::Object(object)) => {
            let keys: Vec<&str> = object.keys().take(8).map(String::as_str).collect();
            if keys.is_empty() {
                "接口返回成功，但响应是空对象".to_string()
            } else {
                format!(
                    "接口返回成功，但没有找到模型数组；顶层字段：{}",
                    keys.join(", ")
                )
            }
        }
        Some(_) => "接口返回成功，但响应不是对象或数组".to_string(),
    }
}

fn as_u64(value: Option<&Value>) -> Option<u64> {
    match value? {
        Value::Number(number) => number.as_u64().or_else(|| {
            number
                .as_f64()
                .filter(|value| *value >= 0.0)
                .map(|value| value as u64)
        }),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn as_f64(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn first_u64(value: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|key| as_u64(value.get(*key)))
}

fn parse_price(value: &Value) -> Option<f64> {
    value
        .get("price")
        .and_then(|price| as_f64(Some(price)))
        .or_else(|| as_f64(Some(value)))
}

fn pair_from(
    input: Option<f64>,
    output: Option<f64>,
    cache: Option<f64>,
) -> Option<(Option<f64>, Option<f64>, Option<f64>)> {
    if input.is_some() || output.is_some() || cache.is_some() {
        Some((input, output, cache))
    } else {
        None
    }
}

/// Normalize the many price dialects into **USD per 1M tokens**:
///
/// - models.dev / OpenCode `cost.text.input.price` → already per 1M
/// - OpenRouter / SambaNova `pricing.prompt` → per token, multiplied by 1M
/// - Requesty `input_price` / `cached_price` → per token, multiplied by 1M
/// - Chutes `price.input.usd` → already per 1M
/// - DeepInfra `metadata.pricing.input_tokens` → already per 1M
/// - Novita `pricing.prompt.price_per_m_decimal` → already per 1M
fn parse_cost(item: &Value) -> (Option<f64>, Option<f64>, Option<f64>) {
    if let Some(cost) = item.get("cost") {
        // models.dev v2 / OpenCode: cost.text.input.price, cost.text.output.price
        let text = cost.get("text");
        let input = text
            .and_then(|text| text.get("input"))
            .and_then(parse_price)
            .or_else(|| cost.get("input").and_then(parse_price));
        let output = text
            .and_then(|text| text.get("output"))
            .and_then(parse_price)
            .or_else(|| cost.get("output").and_then(parse_price));
        let cache_read = text
            .and_then(|text| text.get("input"))
            .and_then(|input| input.get("cache"))
            .and_then(|cache| as_f64(cache.get("read")))
            .or_else(|| {
                cost.get("input")
                    .and_then(|input| input.get("cache"))
                    .and_then(|cache| as_f64(cache.get("read")))
            })
            .or_else(|| as_f64(cost.get("cache_read")));
        if let Some(result) = pair_from(input, output, cache_read) {
            return result;
        }
    }

    // Explicit "per 1M" fields.
    for (input_key, output_key) in [
        ("prompt_token_price_per_m", "completion_token_price_per_m"),
        ("input_price_per_m", "output_price_per_m"),
        ("input_price_per_million", "output_price_per_million"),
    ] {
        if let Some(result) = pair_from(
            as_f64(item.get(input_key)),
            as_f64(item.get(output_key)),
            None,
        ) {
            return result;
        }
    }

    if let Some(pricing) = item.get("pricing") {
        // Objects such as Novita's pricing.prompt.price_per_m_decimal.
        let input = as_f64(
            pricing
                .get("prompt")
                .and_then(|value| value.get("price_per_m_decimal")),
        )
        .or_else(|| {
            as_f64(
                pricing
                    .get("prompt")
                    .and_then(|value| value.get("price_per_m")),
            )
        })
        .or_else(|| {
            as_f64(
                pricing
                    .get("input")
                    .and_then(|value| value.get("price_per_m_decimal")),
            )
        })
        .or_else(|| {
            as_f64(
                pricing
                    .get("input")
                    .and_then(|value| value.get("price_per_m")),
            )
        })
        // DeepInfra-style pricing.input_tokens.
        .or_else(|| as_f64(pricing.get("input_tokens")));
        let output = as_f64(
            pricing
                .get("completion")
                .and_then(|value| value.get("price_per_m_decimal")),
        )
        .or_else(|| {
            as_f64(
                pricing
                    .get("completion")
                    .and_then(|value| value.get("price_per_m")),
            )
        })
        .or_else(|| {
            as_f64(
                pricing
                    .get("output")
                    .and_then(|value| value.get("price_per_m_decimal")),
            )
        })
        .or_else(|| {
            as_f64(
                pricing
                    .get("output")
                    .and_then(|value| value.get("price_per_m")),
            )
        })
        .or_else(|| as_f64(pricing.get("output_tokens")));
        let cache = as_f64(
            pricing
                .get("input_cache_read")
                .and_then(|value| value.get("price_per_m_decimal")),
        )
        .or_else(|| {
            as_f64(
                pricing
                    .get("input_cache_read")
                    .and_then(|value| value.get("price_per_m")),
            )
        })
        .or_else(|| as_f64(pricing.get("cached_price_per_m")));
        if let Some(result) = pair_from(input, output, cache) {
            return result;
        }

        // Plain `pricing.input` / `pricing.output` are per 1M in the dialects
        // we have seen so far (models.dev compatible endpoints).
        let input = as_f64(pricing.get("input"));
        let output = as_f64(pricing.get("output"));
        if let Some(result) = pair_from(input, output, cache) {
            return result;
        }
    }

    if let Some(metadata) = item.get("metadata") {
        if let Some(pricing) = metadata.get("pricing") {
            let input = as_f64(pricing.get("input_tokens"));
            let output = as_f64(pricing.get("output_tokens"));
            let cache = as_f64(pricing.get("input_cache_read"));
            if let Some(result) = pair_from(input, output, cache) {
                return result;
            }
        }
    }

    // Chutes: price.input.usd / price.output.usd are already per 1M.
    if let Some(price) = item.get("price") {
        let input = as_f64(price.get("input").and_then(|value| value.get("usd")))
            .or_else(|| as_f64(price.get("input")));
        let output = as_f64(price.get("output").and_then(|value| value.get("usd")))
            .or_else(|| as_f64(price.get("output")));
        let cache = as_f64(
            price
                .get("input_cache_read")
                .and_then(|value| value.get("usd")),
        );
        if let Some(result) = pair_from(input, output, cache) {
            return result;
        }
    }

    // Requesty: top-level per-token fields.
    let input = as_f64(item.get("input_price")).map(|value| value * 1_000_000.0);
    let output = as_f64(item.get("output_price")).map(|value| value * 1_000_000.0);
    let cache = as_f64(item.get("cached_price")).map(|value| value * 1_000_000.0);
    if let Some(result) = pair_from(input, output, cache) {
        return result;
    }

    // Requesty also exposes tiered pricing arrays; use the first usable tier.
    if let Some(tiers) = item.get("pricing").and_then(Value::as_array) {
        for tier in tiers {
            let input = as_f64(tier.get("input_price")).map(|value| value * 1_000_000.0);
            let output = as_f64(tier.get("output_price")).map(|value| value * 1_000_000.0);
            let cache = as_f64(tier.get("cached_price")).map(|value| value * 1_000_000.0);
            if let Some(result) = pair_from(input, output, cache) {
                return result;
            }
        }
    }

    // OpenRouter / SambaNova: pricing.prompt and pricing.completion are per token.
    if let Some(pricing) = item.get("pricing") {
        let prompt = as_f64(pricing.get("prompt")).map(|value| value * 1_000_000.0);
        let completion = as_f64(pricing.get("completion")).map(|value| value * 1_000_000.0);
        let cache = as_f64(pricing.get("input_cache_read"))
            .map(|value| value * 1_000_000.0)
            .or_else(|| as_f64(pricing.get("cached_price")).map(|value| value * 1_000_000.0));
        if let Some(result) = pair_from(prompt, completion, cache) {
            return result;
        }
    }

    (None, None, None)
}

/// Normalized billing classification for any provider's `/models` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelBilling {
    Free,
    Paid,
    Unknown,
}

/// Single entry point to decide whether a model is free or charged.
/// Vendors expose different pricing dialects; `extract_model_infos/parse_cost`
/// normalizes all of them into USD per 1M input/output tokens first.
pub fn classify_model_billing(info: &ModelInfo) -> ModelBilling {
    let input = info.cost_input;
    let output = info.cost_output;
    if input == Some(0.0) && output == Some(0.0) {
        return ModelBilling::Free;
    }
    if input.is_some_and(|value| value > 0.0) || output.is_some_and(|value| value > 0.0) {
        return ModelBilling::Paid;
    }
    ModelBilling::Unknown
}

/// Parse `/models` into ids plus whatever context/price metadata the provider exposes.
///
/// Providers disagree on the envelope: most use `{ data: [...] }`, Google uses
/// `{ models: [...] }`, some use a bare array, a few expose `{ models: { id: {...} } }`.
/// We accept all of them and only fall back to the object-map form when no array
/// produced a model, so normal providers keep the fast path.
pub fn extract_model_infos(style: &str, value: &Value) -> Vec<ModelInfo> {
    let mut out: Vec<ModelInfo> = Vec::new();
    for item in model_items(style, value) {
        match item {
            Value::String(id) => {
                let id = normalize_id(style, id);
                if !id.is_empty() {
                    out.push(ModelInfo {
                        id,
                        ..Default::default()
                    });
                }
            }
            Value::Object(_) => {
                if let Some(info) = model_info(style, item, None) {
                    out.push(info);
                }
            }
            _ => {}
        }
    }

    if out.is_empty() {
        if let Some(map) = model_map(value) {
            for (key, item) in map {
                if let Some(info) = model_info(style, item, Some(key)) {
                    out.push(info);
                }
            }
        }
    }

    out.sort_by(|a, b| a.id.cmp(&b.id));
    out.dedup_by(|a, b| a.id == b.id);
    out
}

fn model_items<'a>(style: &str, value: &'a Value) -> Vec<&'a Value> {
    if let Some(items) = value.as_array() {
        return items.iter().collect();
    }
    let keys: &[&str] = if style == "google" {
        &["models", "data", "result", "items"]
    } else {
        &[
            "data",
            "models",
            "result",
            "items",
            "model_list",
            "modelList",
        ]
    };
    for key in keys {
        if let Some(items) = value.get(*key).and_then(Value::as_array) {
            return items.iter().collect();
        }
    }
    for outer in ["data", "result", "payload"] {
        if let Some(inner) = value.get(outer) {
            for key in keys {
                if let Some(items) = inner.get(*key).and_then(Value::as_array) {
                    return items.iter().collect();
                }
            }
        }
    }
    Vec::new()
}

fn model_map(value: &Value) -> Option<&serde_json::Map<String, Value>> {
    let keys: &[&str] = &["models", "data"];
    for key in keys {
        if let Some(map) = value.get(*key).and_then(Value::as_object) {
            return Some(map);
        }
    }
    for outer in ["data", "result"] {
        if let Some(inner) = value.get(outer) {
            for key in keys {
                if let Some(map) = inner.get(*key).and_then(Value::as_object) {
                    return Some(map);
                }
            }
        }
    }
    None
}

fn model_info(style: &str, item: &Value, fallback_id: Option<&str>) -> Option<ModelInfo> {
    // In `{ "models": { "id": {...} } }` envelopes the map key is the model ID,
    // even when the value also contains a human-readable `name`.
    let id = fallback_id.map(|id| normalize_id(style, id)).or_else(|| {
        match style {
            "google" => item
                .get("name")
                .or_else(|| item.get("id"))
                .or_else(|| item.get("model")),
            _ => item
                .get("id")
                .or_else(|| item.get("model"))
                .or_else(|| item.get("name")),
        }
        .and_then(Value::as_str)
        .map(|id| normalize_id(style, id))
    })?;
    if id.is_empty() {
        return None;
    }
    let name = item
        .get("display_name")
        .or_else(|| item.get("displayName"))
        .or_else(|| item.get("name"))
        .and_then(Value::as_str)
        .filter(|name| style != "google" || !name.starts_with("models/"))
        .map(str::to_string);
    let context = first_u64(
        item,
        &[
            "context_length",
            "context_window",
            "context",
            "context_size",
            "max_context_length",
            "max_context_tokens",
            "n_ctx",
            "max_position_embeddings",
        ],
    )
    .or_else(|| {
        item.get("limit")
            .and_then(|limit| as_u64(limit.get("context")))
    })
    .or_else(|| {
        item.get("top_provider")
            .and_then(|provider| as_u64(provider.get("context_length")))
    })
    .or_else(|| {
        item.get("metadata").and_then(|metadata| {
            first_u64(
                metadata,
                &[
                    "context_length",
                    "context_window",
                    "context",
                    "context_size",
                ],
            )
        })
    });
    let output = first_u64(
        item,
        &[
            "max_completion_tokens",
            "max_output_tokens",
            "max_output_length",
            "max_new_tokens",
            "max_tokens",
        ],
    )
    .or_else(|| {
        item.get("limit")
            .and_then(|limit| as_u64(limit.get("output")))
    })
    .or_else(|| {
        item.get("top_provider")
            .and_then(|provider| as_u64(provider.get("max_completion_tokens")))
    })
    .or_else(|| {
        item.get("metadata").and_then(|metadata| {
            first_u64(
                metadata,
                &[
                    "max_output_tokens",
                    "max_completion_tokens",
                    "max_new_tokens",
                ],
            )
        })
    });
    let (cost_input, cost_output, cost_cache_read) = parse_cost(item);
    Some(ModelInfo {
        id,
        name,
        context,
        output,
        cost_input,
        cost_output,
        cost_cache_read,
        tools: extract_tools(item),
        reasoning: extract_reasoning(item),
        family: item
            .get("family")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        release_date: extract_release_date(item),
    })
}

/// 工具调用能力：只采信显式字段，缺失时保持 None，不臆测。
fn extract_tools(item: &Value) -> Option<bool> {
    for key in ["tool_call", "tool_calling", "function_calling", "supports_tools"] {
        if let Some(value) = item.get(key).and_then(Value::as_bool) {
            return Some(value);
        }
    }
    if let Some(value) = item.get("tools").and_then(Value::as_bool) {
        return Some(value);
    }
    for outer in ["capabilities", "architecture", "features"] {
        if let Some(value) = item.get(outer).and_then(|inner| {
            inner
                .get("function_calling")
                .or_else(|| inner.get("tool_call"))
                .or_else(|| inner.get("tools"))
                .and_then(Value::as_bool)
        }) {
            return Some(value);
        }
    }
    for key in ["supported_parameters", "features", "capabilities", "parameters"] {
        if let Some(list) = item.get(key).and_then(Value::as_array) {
            let names: Vec<&str> = list.iter().filter_map(Value::as_str).collect();
            if names.iter().any(|name| {
                matches!(
                    *name,
                    "tools" | "tool_choice" | "function_calling" | "tool_call"
                )
            }) {
                return Some(true);
            }
        }
    }
    None
}

fn extract_reasoning(item: &Value) -> Option<bool> {
    for key in ["reasoning", "supports_reasoning", "thinking"] {
        if let Some(value) = item.get(key).and_then(Value::as_bool) {
            return Some(value);
        }
    }
    if let Some(value) = item.get("capabilities").and_then(|inner| {
        inner
            .get("reasoning")
            .or_else(|| inner.get("thinking"))
            .and_then(Value::as_bool)
    }) {
        return Some(value);
    }
    if let Some(list) = item
        .get("supported_parameters")
        .and_then(Value::as_array)
    {
        if list
            .iter()
            .filter_map(Value::as_str)
            .any(|name| name == "reasoning" || name == "include_reasoning")
        {
            return Some(true);
        }
    }
    None
}

/// 发布日期：支持 `YYYY-MM-DD`、`YYYYMMDD` 与 Unix 秒/毫秒。
fn extract_release_date(item: &Value) -> Option<u64> {
    for key in ["release_date", "released", "created", "created_at"] {
        let Some(value) = item.get(key) else {
            continue;
        };
        if let Some(number) = value.as_u64() {
            return Some(if number > 100_000_000_000 {
                number / 1000
            } else {
                number
            });
        }
        if let Some(text) = value.as_str() {
            if let Some(ts) = parse_date(text) {
                return Some(ts);
            }
        }
    }
    None
}

/// 极简公历日期 → Unix 秒（UTC），只处理 `YYYY-MM-DD` / `YYYYMMDD`。
pub(crate) fn parse_date(text: &str) -> Option<u64> {
    let trimmed = text.trim();
    let digits: String = trimmed.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() < 8 {
        return None;
    }
    let year: i64 = digits[0..4].parse().ok()?;
    let month: u32 = digits[4..6].parse().ok()?;
    let day: u32 = digits[6..8].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Howard Hinnant's days_from_civil.
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    if days < 0 {
        return None;
    }
    Some(days as u64 * 86_400)
}

fn normalize_id(style: &str, id: &str) -> String {
    let id = id.trim();
    if style == "google" {
        id.trim_start_matches("models/").to_string()
    } else {
        id.to_string()
    }
}

fn chat_text(style: &str, value: &Value) -> Option<String> {
    match style {
        "anthropic" => value
            .get("content")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("text"))
            .and_then(Value::as_str)
            .map(str::to_string),
        "google" => value
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("content"))
            .and_then(|content| content.get("parts"))
            .and_then(Value::as_array)
            .and_then(|parts| parts.first())
            .and_then(|part| part.get("text"))
            .and_then(Value::as_str)
            .map(str::to_string),
        _ => value
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("message"))
            .and_then(|message| message.get("content"))
            .and_then(Value::as_str)
            .map(str::to_string),
    }
}

fn error_text(parsed: Option<&Value>, body: &str) -> String {
    let message = parsed
        .and_then(|value| {
            value
                .get("error")
                .and_then(|error| error.get("message"))
                .or_else(|| value.get("message"))
                .or_else(|| value.get("error"))
                .and_then(Value::as_str)
        })
        .unwrap_or(body);
    truncate(message, MAX_ERROR)
}

fn normalize_model(style: &str, model: &str) -> String {
    match style {
        "google" => model
            .trim_start_matches("models/")
            .rsplit('/')
            .next()
            .unwrap_or(model)
            .to_string(),
        "anthropic" => model
            .strip_prefix("anthropic/")
            .unwrap_or(model)
            .to_string(),
        _ => model.to_string(),
    }
}

fn truncate(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

fn redact(text: &str, secret: Option<&str>) -> String {
    let mut out = text.to_string();
    if let Some(secret) = secret {
        if secret.len() >= 6 {
            out = out.replace(secret, "***");
        }
    }
    truncate(&out, MAX_ERROR)
}

/// Normalize a user-entered base URL: add https:// when missing, drop trailing slash.
pub fn normalize_base_url(input: &str) -> String {
    let trimmed = input.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    }
}

/// Used by the UI to prefill the key file path from `{file:...}`.
pub fn default_key_path(provider_id: &str) -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config")
        .join("relay")
        .join("keys")
        .join(format!("{provider_id}.key"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_base_urls() {
        assert_eq!(
            normalize_base_url("api.example.com/v1/"),
            "https://api.example.com/v1"
        );
        assert_eq!(
            normalize_base_url("http://127.0.0.1:1234/v1"),
            "http://127.0.0.1:1234/v1"
        );
        assert_eq!(normalize_base_url("  "), "");
    }

    #[test]
    fn extracts_openai_and_google_models() {
        let openai = json!({
            "data": [
                { "id": "b", "context_length": 128000, "pricing": { "prompt": "0.000001", "completion": "0.000002" } },
                { "id": "a" },
                { "id": "a" }
            ]
        });
        let openai_models = extract_model_infos("openai", &openai);
        assert_eq!(openai_models.len(), 2);
        let opencode = json!({
            "data": [{
                "id": "free-model",
                "limit": { "context": 1000, "output": 100 },
                "cost": { "text": {
                    "input": { "price": 0, "cache": { "read": 0.01 } },
                    "output": { "price": 0 }
                } }
            }, {
                "id": "paid-model",
                "limit": { "context": 2000, "output": 200 },
                "cost": { "text": {
                    "input": { "price": 2 },
                    "output": { "price": 10 }
                } }
            }]
        });
        let models = extract_model_infos("openai", &opencode);
        let free = models
            .iter()
            .find(|model| model.id == "free-model")
            .unwrap();
        let paid = models
            .iter()
            .find(|model| model.id == "paid-model")
            .unwrap();
        assert_eq!(free.cost_input, Some(0.0));
        assert_eq!(free.cost_output, Some(0.0));
        assert_eq!(free.cost_cache_read, Some(0.01));
        assert_eq!(paid.cost_input, Some(2.0));
        assert_eq!(paid.cost_output, Some(10.0));
        assert_eq!(openai_models[0].id, "a");
        assert_eq!(openai_models[1].id, "b");
        assert_eq!(openai_models[1].context, Some(128000));
        assert_eq!(openai_models[1].cost_input, Some(1.0));
        assert_eq!(openai_models[1].cost_output, Some(2.0));

        let google =
            json!({ "models": [{ "name": "models/gemini-4" }, { "name": "models/gemini-3" }] });
        let models = extract_model_infos("google", &google);
        assert_eq!(
            models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["gemini-3", "gemini-4"]
        );
    }

    #[test]
    fn extracts_alternative_envelopes() {
        let root = json!([{ "id": "b" }, { "id": "a" }]);
        assert_eq!(
            extract_model_infos("openai", &root)
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"]
        );

        let strings = json!({ "data": ["b", "a"] });
        assert_eq!(
            extract_model_infos("openai", &strings)
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"]
        );

        let nested = json!({ "result": { "models": [{ "id": "x" }] } });
        let models = extract_model_infos("openai", &nested);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "x");

        let object_map = json!({
            "models": {
                "gpt-4": { "name": "GPT-4", "context_length": 8192 },
                "gpt-3.5": {}
            }
        });
        let models = extract_model_infos("openai", &object_map);
        assert_eq!(
            models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["gpt-3.5", "gpt-4"]
        );
        assert_eq!(
            models
                .iter()
                .find(|model| model.id == "gpt-4")
                .and_then(|model| model.context),
            Some(8192)
        );

        let name_only = json!({ "data": [{ "name": "org/model" }] });
        let models = extract_model_infos("openai", &name_only);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "org/model");
    }

    #[test]
    fn normalizes_provider_specific_prices() {
        let requesty = json!({
            "data": [{
                "id": "vertex/gemini-4-neon",
                "input_price": 3e-6,
                "output_price": 1.5e-5,
                "cached_price": 1.5e-7,
                "context_window": 1048576,
                "max_output_tokens": 65536
            }]
        });
        let model = &extract_model_infos("openai", &requesty)[0];
        assert_eq!(model.cost_input, Some(3.0));
        assert_eq!(model.cost_output, Some(15.0));
        assert_eq!(model.cost_cache_read, Some(0.15));
        assert_eq!(model.context, Some(1048576));
        assert_eq!(model.output, Some(65536));

        let chutes = json!({
            "data": [{
                "id": "Qwen/Qwen3.8-27B-TEE",
                "price": {
                    "input": { "usd": 0.039 },
                    "output": { "usd": 1.25 },
                    "input_cache_read": { "usd": 0.0039 }
                },
                "pricing": { "prompt": 0.039, "completion": 1.25 },
                "context_length": 262144,
                "max_output_length": 65536
            }]
        });
        let model = &extract_model_infos("openai", &chutes)[0];
        assert_eq!(model.cost_input, Some(0.039));
        assert_eq!(model.cost_output, Some(1.25));
        assert_eq!(model.cost_cache_read, Some(0.0039));
        assert_eq!(model.context, Some(262144));
        assert_eq!(model.output, Some(65536));

        let deepinfra = json!({
            "data": [{
                "id": "google/gemini-3.7-flash",
                "metadata": {
                    "context_length": 1000000,
                    "max_tokens": 1000000,
                    "pricing": { "input_tokens": 0.75, "output_tokens": 3.75 }
                }
            }]
        });
        let model = &extract_model_infos("openai", &deepinfra)[0];
        assert_eq!(model.cost_input, Some(0.75));
        assert_eq!(model.cost_output, Some(3.75));
        assert_eq!(model.context, Some(1000000));
        assert_eq!(model.output, None);

        let novita = json!({
            "data": [{
                "id": "tencent/hy4-flash",
                "pricing": {
                    "prompt": { "price_per_m": 350, "price_per_m_decimal": "0.035" },
                    "completion": { "price_per_m": 1405, "price_per_m_decimal": "0.1405" }
                },
                "context_size": 1000000,
                "max_output_tokens": 64000,
                "display_name": "Hy4 Flash"
            }]
        });
        let model = &extract_model_infos("openai", &novita)[0];
        assert_eq!(model.cost_input, Some(0.035));
        assert_eq!(model.cost_output, Some(0.1405));
        assert_eq!(model.context, Some(1000000));
        assert_eq!(model.output, Some(64000));
        assert_eq!(model.name.as_deref(), Some("Hy4 Flash"));
    }

    #[test]
    fn explains_empty_model_payloads() {
        let body = Body {
            text: "{}".into(),
            bytes: 2,
            truncated: false,
        };
        let parsed: Value = serde_json::from_str(&body.text).unwrap();
        assert!(describe_empty_models(Some(&parsed), &body).contains("空对象"));

        let body = Body {
            text: "not json".into(),
            bytes: 8,
            truncated: false,
        };
        assert!(describe_empty_models(None, &body).contains("不是有效 JSON"));
    }

    #[test]
    fn normalizes_model_names() {
        assert_eq!(
            normalize_model("google", "models/gemini-4-carbon"),
            "gemini-4-carbon"
        );
        assert_eq!(
            normalize_model("google", "google/gemini-4-carbon"),
            "gemini-4-carbon"
        );
        assert_eq!(
            normalize_model("anthropic", "anthropic/claude-sonnet-5-5"),
            "claude-sonnet-5-5"
        );
        assert_eq!(
            normalize_model("openai", "openai/gpt-6.2-sol"),
            "openai/gpt-6.2-sol"
        );
    }

    #[test]
    fn infers_auth_style() {
        assert_eq!(
            infer_auth_style("https://api.anthropic.com/v1", None),
            "anthropic"
        );
        assert_eq!(
            infer_auth_style("https://generativelanguage.googleapis.com/v1beta", None),
            "google"
        );
        assert_eq!(infer_auth_style("http://127.0.0.1:11434/v1", None), "none");
        assert_eq!(infer_auth_style("http://127.0.0.1:4000/v1", None), "openai");
        assert_eq!(
            infer_auth_style("https://openrouter.ai/api/v1", None),
            "openai"
        );
    }

    #[test]
    fn classifies_model_billing_across_vendor_shapes() {
        let free = extract_model_infos(
            "openai",
            &json!({"data":[{"id":"free","pricing":{"prompt":0,"completion":0}}]}),
        );
        assert_eq!(classify_model_billing(&free[0]), ModelBilling::Free);
        let paid = extract_model_infos(
            "openai",
            &json!({"data":[{"id":"paid","pricing":{"prompt":0.000001,"completion":0.000002}}]}),
        );
        assert_eq!(classify_model_billing(&paid[0]), ModelBilling::Paid);
        let unknown = extract_model_infos("openai", &json!({"data":[{"id":"unknown"}]}));
        assert_eq!(classify_model_billing(&unknown[0]), ModelBilling::Unknown);
    }

    #[test]
    fn routes_image_video_endpoints_and_detects_hints() {
        assert_eq!(infer_probe_kind("openai", "agnes-image-2.5-flash"), ProbeKind::Image);
        assert_eq!(infer_probe_kind("openai", "agnes-video-3.0-preview"), ProbeKind::Video);
        assert_eq!(infer_probe_kind("openai", "agnes-2.5-flash"), ProbeKind::Chat);
        let hint = extract_generation_endpoint_hint(
            "400: 请使用 /v1/videos/generations 或 /v1/images/generations",
            ProbeKind::Video,
        );
        assert_eq!(hint.as_deref(), Some("/v1/videos/generations"));
        assert_eq!(
            resolve_endpoint_from_hint("https://api.agnes-ai.cn/v1", "/v1/videos/generations"),
            "https://api.agnes-ai.cn/v1/videos/generations"
        );
        let video_body = probe_body_for("openai", ProbeKind::Video, "agnes-video-2.5");
        assert_eq!(video_body.get("mode").and_then(Value::as_str), Some("text"));
        assert_eq!(video_body.get("seconds").and_then(Value::as_str), Some("5"));
        let sys_hint = extract_generation_endpoint_hint(
            "模型 agnes-sys1-1.0 是 System One 模型，请使用 /v1/systemone",
            ProbeKind::Chat,
        );
        assert_eq!(sys_hint.as_deref(), Some("/v1/systemone"));
    }

    #[test]
    fn cloudflare_models_use_native_search_shape() {
        let base = "https://api.cloudflare.com/client/v4/accounts/acct/ai/v1";
        assert_eq!(
            cloudflare_model_search_url(base).as_deref(),
            Some("https://api.cloudflare.com/client/v4/accounts/acct/ai/models/search")
        );
        let value = json!({
            "success": true,
            "result": [
                {"name": "@cf/meta/llama-3.1-8b-instruct", "description": "Llama", "task": {"name": "Text Generation"}},
                {"name": "@cf/black-forest-labs/flux-1-schnell", "description": "Flux", "task": {"name": "Text-to-Image"}}
            ]
        });
        let models = extract_cloudflare_models(&value);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "@cf/meta/llama-3.1-8b-instruct");
        assert_eq!(models[0].tools, Some(true));
    }

    #[test]
    fn quota_errors_mark_paid_not_unusable() {
        let detail = "403 insufficient quota, 请充值额度";
        assert!(is_billing_quota_error(Some(403), Some(detail)));
        assert_eq!(
            classify_chat_attempt("openai", 403, r#"{"error":{"message":"insufficient quota"}}"#, None).0,
            UseOutcome::Inconclusive
        );
        assert_eq!(
            classify_chat_attempt("openai", 403, r#"{"error":{"message":"forbidden by policy"}}"#, None).0,
            UseOutcome::Unusable
        );
    }
}
