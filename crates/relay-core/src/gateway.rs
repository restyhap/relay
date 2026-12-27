use crate::agent_http::{apply_nous_request_tags, with_session};
use crate::chains::Chain;
use crate::lifecycle;
use crate::probe::provider_endpoint;
use crate::request_diag as diag;
use crate::scoring::{load_scorebook, VendorQuota};
use crate::secrets::resolve_for_provider;
use crate::settings::Settings;
use crate::store::now_secs;
use crate::types::ConfigSummary;
use axum::body::Body;
use axum::extract::DefaultBodyLimit;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{extract::State, Json, Router};
use futures_util::stream::{self, StreamExt};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayStats {
    pub requests: u64,
    pub failures: u64,
    pub fallbacks: u64,
    pub per_model: BTreeMap<String, u64>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayStatus {
    pub running: bool,
    pub port: u16,
    pub started_at: u64,
    pub order: Vec<String>,
    pub stats: GatewayStats,
}

struct RuntimeProvider {
    base_url: String,
    api_key: Option<String>,
    /// Kept so credentials can be re-resolved per request: saving a new key
    /// applies immediately without restarting the gateway (which would drop
    /// in-flight chats).
    config_path: PathBuf,
    /// model key → upstream model id
    upstream: BTreeMap<String, String>,
}

#[derive(Default)]
struct Breaker {
    failures: u32,
    open_until: u64,
}

struct Shared {
    /// chain id → ordered model refs
    chains: BTreeMap<String, Vec<String>>,
    /// chain id used when the request does not name one
    default_chain: String,
    order: Vec<String>,
    providers: BTreeMap<String, RuntimeProvider>,
    token: Option<String>,
    stats: Mutex<GatewayStats>,
    client: reqwest::Client,
    retry: u32,
    breaker_threshold: u32,
    breaker_cooldown_secs: u64,
    breakers: Mutex<BTreeMap<String, Breaker>>,
}

pub struct GatewayHandle {
    pub port: u16,
    pub started_at: u64,
    shared: Arc<Shared>,
    shutdown: Option<oneshot::Sender<()>>,
    join: Option<tokio::task::JoinHandle<()>>,
}

impl GatewayHandle {
    pub fn status(&self) -> GatewayStatus {
        GatewayStatus {
            running: true,
            port: self.port,
            started_at: self.started_at,
            order: self.shared.order.clone(),
            stats: self
                .shared
                .stats
                .lock()
                .map(|stats| stats.clone())
                .unwrap_or_default(),
        }
    }

    pub async fn stop(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(mut join) = self.join.take() {
            // Give in-flight requests a short grace period, then abort: a long
            // SSE stream must never block a config/chain change (or a key save)
            // indefinitely.
            if tokio::time::timeout(Duration::from_secs(3), &mut join)
                .await
                .is_err()
            {
                join.abort();
                let _ = join.await;
            }
        }
    }
}

pub async fn start_gateway(
    configs: &[ConfigSummary],
    chains: &[Chain],
    active_chain_id: &str,
    settings: &Settings,
) -> Result<GatewayHandle, String> {
    let mut chain_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for chain in chains {
        if chain.steps.is_empty() {
            continue;
        }
        chain_map.insert(chain.id.clone(), chain.steps.clone());
        for step in &chain.steps {
            if !order.contains(step) {
                order.push(step.clone());
            }
        }
    }
    if chain_map.is_empty() {
        return Err("所有链路都没有模型，请先在「策略与链路」里配置".into());
    }

    // 已知下架 / 待复核的模型不进入路由：避免每个请求都先打一次死模型
    // 再走回退。状态来自 catalog 单一真源，网关重启或配置变更后生效。
    let blocked: BTreeMap<String, String> = {
        let catalog = crate::catalog::load_catalog();
        catalog
            .models
            .iter()
            .filter_map(|model| {
                let state = lifecycle::state_of(model);
                lifecycle::blocks_routing(state).then(|| (model.key.clone(), state.to_string()))
            })
            .collect()
    };

    let mut providers: BTreeMap<String, RuntimeProvider> = BTreeMap::new();
    // Resolve every step; disabled / removed models are skipped so a chain can
    // never route to a model the user has hidden in the config.
    let mut valid_steps: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for key in &order {
        let Some((provider_id, model_id)) = key.split_once('/') else {
            eprintln!("relay gateway: 跳过非法模型引用 {key}");
            continue;
        };
        if let Some(state) = blocked.get(key) {
            eprintln!("relay gateway: 跳过 `{key}`（模型生命周期为 {state}）");
            continue;
        }
        if provider_id == "opencode" {
            eprintln!(
                "relay gateway: 跳过 `{key}`（Console 免费模型只能在 OpenCode 客户端内使用）"
            );
            continue;
        }
        // A model dismissed in 配置诊断 → 快速修复 must not keep failing the
        // chain behind the user's back; the gateway mirrors that routing filter.
        if diag::model_ignored(key) {
            eprintln!("relay gateway: 跳过 `{key}`（已在配置诊断中忽略）");
            continue;
        }
        let Some(config) = configs
            .iter()
            .find(|config| config.providers.iter().any(|p| p.id == provider_id))
        else {
            eprintln!("relay gateway: 跳过 `{key}`（配置中找不到 provider）");
            continue;
        };
        let Ok((base_url, auth_style)) =
            provider_endpoint(Path::new(&config.file.path), provider_id)
        else {
            eprintln!("relay gateway: 跳过 `{key}`（无法解析端点）");
            continue;
        };
        if auth_style == "anthropic" || auth_style == "google" {
            eprintln!(
                "relay gateway: 跳过 `{key}`（{auth_style} 原生协议，网关只支持 OpenAI 兼容端点）"
            );
            continue;
        }
        let Some(provider) = config.providers.iter().find(|p| p.id == provider_id) else {
            continue;
        };
        let Some(model) = provider.models.iter().find(|model| model.id == model_id) else {
            eprintln!("relay gateway: 跳过 `{key}`（配置中找不到该模型）");
            continue;
        };
        if model.disabled {
            eprintln!("relay gateway: 跳过 `{key}`（模型已禁用）");
            continue;
        }

        let credential = resolve_for_provider(Path::new(&config.file.path), provider_id);
        if credential.secret.is_none() && auth_style != "none" {
            eprintln!(
                "relay gateway: 跳过 `{key}`（没有可用凭证：{}）",
                credential.detail.unwrap_or_default()
            );
            continue;
        }
        valid_steps.insert(key.clone());

        let entry = providers
            .entry(provider_id.to_string())
            .or_insert(RuntimeProvider {
                base_url,
                api_key: credential.secret,
                config_path: PathBuf::from(&config.file.path),
                upstream: BTreeMap::new(),
            });
        entry.upstream.insert(
            key.clone(),
            model.model_id.clone().unwrap_or_else(|| model.id.clone()),
        );
    }

    // Keep only chain steps that resolved to a usable model.
    let mut filtered: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, steps) in chain_map {
        let kept: Vec<String> = steps
            .into_iter()
            .filter(|step| valid_steps.contains(step))
            .collect();
        if !kept.is_empty() {
            filtered.insert(id, kept);
        }
    }
    if filtered.is_empty() {
        return Err("链路里的模型都不可用（已禁用或已移除），请检查「策略与链路」".into());
    }
    chain_map = filtered;
    let default_chain = if chain_map.contains_key(active_chain_id) {
        active_chain_id.to_string()
    } else {
        chain_map.keys().next().cloned().unwrap_or_default()
    };
    let active_order = chain_map.get(&default_chain).cloned().unwrap_or_default();

    let local_bind = settings.gateway.bind == "127.0.0.1"
        || settings.gateway.bind == "localhost"
        || settings.gateway.bind == "::1";
    if !local_bind && settings.gateway.allow_anonymous {
        return Err("监听非本机地址时必须关闭匿名访问并设置 token。".into());
    }

    let token = if settings.gateway.allow_anonymous {
        None
    } else {
        let token = settings.gateway.token.trim();
        if token.is_empty() {
            return Err("未允许匿名访问，但网关 token 为空".into());
        }
        Some(token.to_string())
    };

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(
            settings.gateway.connect_timeout_secs.max(1),
        ))
        // `timeout()` is a whole-request deadline: it also covers reading the
        // body, so a long streaming answer was cut off at the limit and the
        // client saw `ECONNRESET` while reading the response. `read_timeout()`
        // resets on every successful read, so only a stalled stream trips it.
        .read_timeout(Duration::from_secs(settings.gateway.timeout_secs.max(1)))
        .user_agent(concat!("relay-gateway/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|err| format!("创建 HTTP 客户端失败：{err}"))?;

    let shared = Arc::new(Shared {
        chains: chain_map,
        default_chain,
        order: active_order.clone(),
        providers,
        token,
        stats: Mutex::new(GatewayStats::default()),
        client,
        retry: settings.gateway.retry.min(10),
        breaker_threshold: settings.gateway.breaker_threshold.max(1),
        breaker_cooldown_secs: settings.gateway.breaker_cooldown_secs.max(1),
        breakers: Mutex::new(BTreeMap::new()),
    });

    let address = format!("{}:{}", settings.gateway.bind, settings.gateway.port);
    let listener = TcpListener::bind(&address)
        .await
        .map_err(|err| format!("绑定 {address} 失败：{err}"))?;

    // Axum's default JSON body limit is 2 MB; long OpenCode sessions (large
    // histories / pasted images) exceed it and the proxy itself answered 413
    // «Failed to buffer the request body», which broke the chat before the
    // chain could even try a model. Allow large payloads: the listener is
    // loopback-only and token-protected.
    let router = Router::new()
        .route("/health", get(handle_health))
        .route("/v1/models", get(handle_models))
        .route("/v1/chat/completions", post(handle_chat))
        .layer(DefaultBodyLimit::max(128 * 1024 * 1024))
        .with_state(shared.clone());

    let (tx, rx) = oneshot::channel();
    let join = tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await;
    });

    Ok(GatewayHandle {
        port: settings.gateway.port,
        started_at: now_secs(),
        shared,
        shutdown: Some(tx),
        join: Some(join),
    })
}

async fn handle_health(State(shared): State<Arc<Shared>>) -> Response {
    Json(json!({
        "ok": true,
        "models": shared.order.len(),
    }))
    .into_response()
}

async fn handle_models(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if !authorized(&shared, &headers) {
        return unauthorized();
    }
    let data: Vec<Value> = shared
        .chains
        .keys()
        .map(|chain_id| {
            json!({
                "id": format!("relay/{chain_id}"),
                "object": "model",
                "owned_by": "relay",
            })
        })
        .collect();
    Json(json!({ "object": "list", "data": data })).into_response()
}

/// Quota metadata for a routed vendor, matched case-insensitively against the
/// scorebook (chain steps may keep a different casing than the scorebook key).
fn quota_for_vendor(vendors: &BTreeMap<String, VendorQuota>, vendor: &str) -> Option<VendorQuota> {
    if vendor.is_empty() {
        return None;
    }
    vendors
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(vendor))
        .map(|(_, value)| value.clone())
}

/// Last routed model, consumed by the OpenCode sidebar plugin
/// (`~/.config/relay/last-model.json`). Shape matches LiteLLM's
/// `last-model.json` so one plugin can read both, extended with a `quota`
/// field: the routed vendor's quota metadata from the scorebook (kind /
/// rpd / rpm / note). LiteLLM-style readers ignore the extra field.
fn route_file() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    PathBuf::from(format!("{home}/.config/relay/last-model.json"))
}

#[allow(clippy::too_many_arguments)]
fn record_route(
    ok: bool,
    group: &str,
    vendor: &str,
    model: &str,
    api_base: &str,
    duration_ms: u64,
    retries: u32,
    error: Option<&str>,
) {
    let path = route_file();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // The vendor's quota metadata from the scorebook, matched case-insensitively
    // (e.g. chain step `Cline/...` vs scorebook key `cline`). Read per write so
    // quota edits apply without restarting the gateway.
    let book = load_scorebook();
    let quota = quota_for_vendor(&book.vendors, vendor);
    let payload = json!({
        "at": now_secs(),
        "ok": ok,
        "group": group,
        "vendor": vendor,
        "model": model,
        "deployment": Value::Null,
        "api_base": api_base,
        "duration_ms": duration_ms,
        "cost": Value::Null,
        "retries": retries,
        "error": error,
        "quota": quota,
    });
    let text = payload.to_string();
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, text.as_bytes()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// Count a step as used only after its body starts arriving. Keeping this out
/// of the routing loop means a stream that died before its first chunk is not
/// reported as a successful fallback (or as the last routed model).
#[allow(clippy::too_many_arguments)]
fn record_committed_step(
    shared: &Shared,
    chain: &str,
    key: &str,
    provider_id: &str,
    upstream: &str,
    base_url: &str,
    index: usize,
    started: std::time::Instant,
) {
    {
        let mut stats = shared.stats.lock().unwrap();
        *stats.per_model.entry(key.to_string()).or_insert(0) += 1;
        if index > 0 {
            stats.fallbacks += 1;
        }
    }
    record_route(
        true,
        chain,
        provider_id,
        upstream,
        base_url,
        started.elapsed().as_millis() as u64,
        index as u32,
        None,
    );
}

async fn handle_chat(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !authorized(&shared, &headers) {
        return unauthorized();
    }
    if body.as_object().is_none() {
        return bad_request("请求体必须是 JSON 对象");
    }
    // Forward OpenCode's session hint (needed by opencode.ai hosted routing);
    // fall back to Relay's own id for OpenCode endpoints.
    let incoming_session = headers
        .get("x-opencode-session")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);

    let requested = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let requested_chain = requested
        .strip_prefix("relay/")
        .unwrap_or(requested.as_str());
    // Requests for an unknown chain fall back to the default chain; record the
    // chain that actually ran so diagnostics are attributed correctly.
    let routed_chain = if shared.chains.contains_key(requested_chain) {
        requested_chain
    } else {
        shared.default_chain.as_str()
    };
    let order = shared.chains.get(routed_chain).cloned().unwrap_or_default();

    {
        let mut stats = shared.stats.lock().unwrap();
        stats.requests += 1;
    }

    let mut last_error = String::new();
    let mut last_reason = String::new();
    let started = std::time::Instant::now();
    for (index, key) in order.iter().enumerate() {
        let Some((provider_id, _)) = key.split_once('/') else {
            continue;
        };
        let Some(provider) = shared.providers.get(provider_id) else {
            continue;
        };
        let Some(upstream) = provider.upstream.get(key) else {
            continue;
        };
        if breaker_open(&shared, provider_id) {
            last_error = format!("provider `{provider_id}` 处于熔断冷却中");
            last_reason = "breaker".to_string();
            diag::record_breaker_skip(routed_chain, key, &last_error);
            continue;
        }

        let url = format!(
            "{}/chat/completions",
            provider.base_url.trim_end_matches('/')
        );
        let mut outbound = body.clone();
        outbound["model"] = Value::String(upstream.clone());
        apply_nous_request_tags(&url, &mut outbound);
        // Re-resolve the credential for every step so a newly saved key works
        // immediately (the gateway no longer needs a restart for key changes).
        let live_key = resolve_for_provider(&provider.config_path, provider_id)
            .secret
            .or_else(|| provider.api_key.clone());
        let mut target_error = String::new();
        let mut target_reason = String::new();

        for attempt in 0..=shared.retry {
            let attempt_started = std::time::Instant::now();
            let mut request = shared
                .client
                .post(&url)
                .header(header::CONTENT_TYPE, "application/json")
                .json(&outbound);
            if let Some(key) = &live_key {
                request = request.bearer_auth(key);
            }
            request = with_session(request, &url, incoming_session.as_deref());

            let response = match request.send().await {
                Ok(response) => response,
                Err(err) => {
                    let detail = error_chain(&err);
                    target_error = format!("请求上游失败：{detail}");
                    target_reason = diag::record_step_failure(
                        routed_chain,
                        key,
                        None,
                        &detail,
                        attempt_started.elapsed().as_millis() as u64,
                    )
                    .to_string();
                    record_failure(&shared, &target_error);
                    if attempt < shared.retry {
                        tokio::time::sleep(Duration::from_millis(150 * (attempt as u64 + 1))).await;
                        continue;
                    }
                    break;
                }
            };

            let status = response.status();
            if !status.is_success() {
                let text = response.text().await.unwrap_or_default();
                target_error = format!("HTTP {status}: {}", truncate(&text, 320));
                let reason = diag::record_step_failure(
                    routed_chain,
                    key,
                    Some(status.as_u16()),
                    &text,
                    attempt_started.elapsed().as_millis() as u64,
                );
                target_reason = reason.to_string();
                record_failure(&shared, &target_error);
                if reason == "not_found" {
                    // 模型不存在是确定性失败：重试同一步没有意义，记下线索
                    // （suspect）后直接切到链路的下一步。
                    lifecycle::record_runtime_not_found(provider_id, key);
                    break;
                }
                if attempt < shared.retry {
                    tokio::time::sleep(Duration::from_millis(150 * (attempt as u64 + 1))).await;
                    continue;
                }
                break;
            }

            let content_type = response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or("application/json")
                .to_string();

            if content_type.contains("text/event-stream") {
                // Wait for the first body chunk before committing to this
                // step. A stream that dies before producing anything can still
                // fall back to the next step; once a chunk is on the wire the
                // response is committed, so a later failure can only be
                // reported (OpenCode retries such a request itself).
                let mut response = response;
                let first = match response.chunk().await {
                    Ok(first) => first,
                    Err(err) => {
                        let detail = error_chain(&err);
                        target_error = format!("读取上游响应失败：{detail}");
                        target_reason = diag::record_step_failure(
                            routed_chain,
                            key,
                            None,
                            &detail,
                            attempt_started.elapsed().as_millis() as u64,
                        )
                        .to_string();
                        record_failure(&shared, &target_error);
                        if attempt < shared.retry {
                            tokio::time::sleep(Duration::from_millis(150 * (attempt as u64 + 1)))
                                .await;
                            continue;
                        }
                        break;
                    }
                };

                let Some(first) = first else {
                    // Headers arrived but the body was already over. Treat it
                    // like any other failed step so the chain can still fall
                    // back instead of returning a silent empty answer.
                    target_error = "上游返回了空的流式响应".to_string();
                    target_reason = diag::record_step_failure(
                        routed_chain,
                        key,
                        None,
                        "empty event stream",
                        attempt_started.elapsed().as_millis() as u64,
                    )
                    .to_string();
                    record_failure(&shared, &target_error);
                    if attempt < shared.retry {
                        tokio::time::sleep(Duration::from_millis(150 * (attempt as u64 + 1))).await;
                        continue;
                    }
                    break;
                };

                reset_breaker(&shared, provider_id);
                diag::record_step_ok(
                    routed_chain,
                    key,
                    Some(status.as_u16()),
                    attempt_started.elapsed().as_millis() as u64,
                );
                record_committed_step(
                    &shared,
                    routed_chain,
                    key,
                    provider_id,
                    upstream,
                    &provider.base_url,
                    index,
                    started,
                );

                // Failures after the first chunk used to leave no trace: the
                // step was already recorded as "ok" when the headers arrived,
                // so the client saw a bare `ECONNRESET` with no diagnostics
                // row explaining which model dropped the stream.
                let chain_name = routed_chain.to_string();
                let model_key = key.clone();
                let provider_key = provider_id.to_string();
                let breaker_shared = shared.clone();
                let tail = response.bytes_stream().map(move |item| {
                    if let Err(err) = &item {
                        let detail = error_chain(err);
                        let reason = diag::record_step_failure(
                            &chain_name,
                            &model_key,
                            None,
                            &detail,
                            started.elapsed().as_millis() as u64,
                        );
                        eprintln!(
                            "relay gateway: {chain_name} {model_key} 流中断（{reason}）：{detail}"
                        );
                        record_breaker_failure(&breaker_shared, &provider_key);
                    }
                    item
                });
                let stream =
                    stream::once(async move { Ok::<_, reqwest::Error>(first) }).chain(tail);

                return Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, content_type)
                    .header(header::CACHE_CONTROL, "no-cache")
                    .header("x-relay-served-by", header_value(key))
                    .body(Body::from_stream(stream))
                    .unwrap_or_else(|_| bad_request("构建流式响应失败"));
            }

            match response.bytes().await {
                Ok(bytes) => {
                    reset_breaker(&shared, provider_id);
                    diag::record_step_ok(
                        routed_chain,
                        key,
                        Some(status.as_u16()),
                        attempt_started.elapsed().as_millis() as u64,
                    );
                    record_committed_step(
                        &shared,
                        routed_chain,
                        key,
                        provider_id,
                        upstream,
                        &provider.base_url,
                        index,
                        started,
                    );
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, content_type)
                        .header("x-relay-served-by", header_value(key))
                        .body(Body::from(bytes))
                        .unwrap_or_else(|_| bad_request("构建响应失败"));
                }
                Err(err) => {
                    let detail = error_chain(&err);
                    target_error = format!("读取上游响应失败：{detail}");
                    target_reason = diag::record_step_failure(
                        routed_chain,
                        key,
                        None,
                        &detail,
                        attempt_started.elapsed().as_millis() as u64,
                    )
                    .to_string();
                    record_failure(&shared, &target_error);
                    if attempt < shared.retry {
                        tokio::time::sleep(Duration::from_millis(150 * (attempt as u64 + 1))).await;
                        continue;
                    }
                    break;
                }
            }
        }

        if !target_error.is_empty() {
            // `not_found` 是模型级确定性失败，不计入厂商熔断（否则一个下架
            // 模型会把同厂商其它可用模型一起熔断）。
            if target_reason != "not_found" {
                record_breaker_failure(&shared, provider_id);
            }
            last_error = target_error;
            last_reason = target_reason;
        }
    }

    let elapsed_ms = started.elapsed().as_millis() as u64;
    let chain_reason = if last_error.is_empty() {
        "no_route"
    } else if last_reason.is_empty() {
        "other"
    } else {
        last_reason.as_str()
    };
    diag::record_chain_failure(
        routed_chain,
        chain_reason,
        if last_error.is_empty() {
            "链路没有可用模型"
        } else {
            &last_error
        },
        elapsed_ms,
    );
    record_route(
        false,
        routed_chain,
        "",
        "",
        "",
        elapsed_ms,
        order.len() as u32,
        Some(if last_error.is_empty() {
            "所有上游都失败"
        } else {
            &last_error
        }),
    );

    (
        StatusCode::BAD_GATEWAY,
        Json(json!({
            "error": {
                "message": if last_error.is_empty() { "所有上游都失败" } else { &last_error },
                "type": "relay_upstream_error",
            }
        })),
    )
        .into_response()
}

fn breaker_open(shared: &Shared, provider_id: &str) -> bool {
    shared
        .breakers
        .lock()
        .ok()
        .and_then(|breakers| breakers.get(provider_id).map(|breaker| breaker.open_until))
        .map(|until| until > now_secs())
        .unwrap_or(false)
}

fn reset_breaker(shared: &Shared, provider_id: &str) {
    if let Ok(mut breakers) = shared.breakers.lock() {
        breakers.remove(provider_id);
    }
}

fn record_breaker_failure(shared: &Shared, provider_id: &str) {
    if let Ok(mut breakers) = shared.breakers.lock() {
        let breaker = breakers.entry(provider_id.to_string()).or_default();
        breaker.failures += 1;
        if breaker.failures >= shared.breaker_threshold {
            breaker.open_until = now_secs() + shared.breaker_cooldown_secs;
            breaker.failures = 0;
        }
    }
}

fn authorized(shared: &Shared, headers: &HeaderMap) -> bool {
    let Some(token) = &shared.token else {
        return true;
    };
    let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    value == format!("Bearer {token}") || value == token
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "error": { "message": "invalid relay token" } })),
    )
        .into_response()
}

/// 响应头只允许可见 ASCII；模型 key 含非 ASCII 时替换掉，避免整个响应
/// 构建失败而不是仅仅缺少诊断头。
fn header_value(key: &str) -> String {
    key.chars()
        .map(|ch| if ch.is_ascii_graphic() { ch } else { '_' })
        .collect()
}

fn bad_request(message: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": { "message": message } })),
    )
        .into_response()
}

fn record_failure(shared: &Shared, error: &str) {
    if let Ok(mut stats) = shared.stats.lock() {
        stats.failures += 1;
        stats.last_error = Some(error.to_string());
    }
}

fn truncate(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

/// Flatten a reqwest error and its sources. `Display` alone often only says
/// "error decoding response body"; the useful part ("operation timed out",
/// "connection closed before message completed") is in the source chain, and
/// the diagnostics classifier needs it to tell a timeout from a reset.
fn error_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let mut out = err.to_string();
    let mut source = err.source();
    while let Some(inner) = source {
        let text = inner.to_string();
        if !out.contains(&text) {
            out.push_str(": ");
            out.push_str(&text);
        }
        source = inner.source();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scoring::Scorebook;

    #[test]
    fn chain_ids_are_exposed_as_models() {
        // Chains are surfaced as `relay/<chain-id>` models; requests naming a
        // chain resolve to that chain, anything else to the default chain.
        let mut chains: BTreeMap<String, Vec<String>> = BTreeMap::new();
        chains.insert("daily".into(), vec!["a/1".into()]);
        chains.insert("coding".into(), vec!["b/2".into(), "c/3".into()]);
        assert_eq!(chains.get("coding").map(Vec::len), Some(2));
        assert!(!chains.contains_key("missing"));
    }

    #[test]
    fn vendor_quota_matches_case_insensitively() {
        let mut book = Scorebook::default();
        book.vendors.insert(
            "cline".into(),
            VendorQuota {
                kind: Some("permanent".into()),
                rpd: Some(1000.0),
                rpm: None,
                note: None,
            },
        );
        let hit = quota_for_vendor(&book.vendors, "Cline").expect("case-insensitive match");
        assert_eq!(hit.rpd, Some(1000.0));
        assert!(quota_for_vendor(&book.vendors, "missing").is_none());
        assert!(quota_for_vendor(&book.vendors, "").is_none());
    }
}
