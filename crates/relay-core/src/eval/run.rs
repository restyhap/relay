//! HTTP orchestration for one evaluation run.
//!
//! Pure judging lives in `judge` / `constraint` / `code` / `agent`; this
//! module only talks to models (the examinee and, optionally, a separate
//! judge model for natural-language rubric points) and collects the
//! verdicts.

use crate::agent_http::{apply_nous_request_tags, with_session};
use crate::eval::agent::{self, AgentTrace, ToolCall};
use crate::eval::bank::{render_prompt, select_cases};
use crate::eval::model::Bank;
use crate::eval::judge::{self, judge_case};
use crate::eval::model::{CaseVerdict, EvalRun, EvalStore};
use crate::eval::report::build_report;
use crate::eval_assets::ASSETS;
use crate::secrets::resolve_for_provider;
use base64::Engine as _;
use futures_util::StreamExt;
use jsonc_parser::parse_to_serde_value;
use reqwest::Client;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Who to call: provider settings from the user's opencode config.
#[derive(Debug, Clone)]
pub struct Endpoint {
    pub base_url: String,
    pub auth_style: String,
    pub key: Option<String>,
    pub model: String,
}

pub fn provider_endpoint(config_path: &Path, provider_id: &str, model: &str) -> Result<Endpoint, String> {
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("解析配置失败：{err}"))?;
    let providers = root
        .get("providers")
        .or_else(|| root.get("provider"))
        .and_then(Value::as_object)
        .ok_or("配置中没有 providers")?;
    let provider = providers
        .get(provider_id)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("找不到 provider `{provider_id}`"))?;
    let settings = provider.get("settings").or_else(|| provider.get("options"));
    let base_url = settings
        .and_then(|c| c.get("baseURL").or_else(|| c.get("baseUrl")))
        .and_then(Value::as_str)
        .ok_or("该 provider 没有 settings.baseURL")?
        .trim_end_matches('/')
        .to_string();
    let package = provider
        .get("package")
        .or_else(|| provider.get("npm"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let auth_style = if package.contains("anthropic") || base_url.contains("anthropic") {
        "anthropic"
    } else if package.contains("google") || base_url.contains("googleapis") {
        "google"
    } else {
        "openai"
    };
    let key = resolve_for_provider(config_path, provider_id)
        .secret
        .filter(|s| !s.is_empty());
    Ok(Endpoint {
        base_url,
        auth_style: auth_style.into(),
        key,
        model: model.into(),
    })
}

/// A free tier can answer 429 for a while. Wait for the quota window instead of
/// recording the case as a skipped/error question; only give up after this many
/// attempts.
const RATE_LIMIT_MAX_ATTEMPTS: u32 = 6;
#[cfg(not(test))]
const RATE_LIMIT_BASE_DELAY: Duration = Duration::from_secs(2);
#[cfg(not(test))]
const RATE_LIMIT_MAX_DELAY: Duration = Duration::from_secs(60);
// Tests exercise the retry loop without really waiting a minute.
#[cfg(test)]
const RATE_LIMIT_BASE_DELAY: Duration = Duration::from_millis(5);
#[cfg(test)]
const RATE_LIMIT_MAX_DELAY: Duration = Duration::from_millis(20);

/// Honour `Retry-After` when the upstream sends it (seconds form), capped so a
/// bogus value cannot stall the whole run.
fn retry_after_delay(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let raw = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    let secs = raw.trim().parse::<u64>().ok()?;
    Some(Duration::from_secs(secs).min(RATE_LIMIT_MAX_DELAY))
}

/// Exponential backoff for 429s without `Retry-After`: 2s, 4s, 8s, … (max 60s).
fn rate_limit_delay(attempt: u32) -> Duration {
    let factor = 1u32 << attempt.saturating_sub(1).min(5);
    (RATE_LIMIT_BASE_DELAY * factor).min(RATE_LIMIT_MAX_DELAY)
}

/// Non-streaming chat completion; returns the assistant message object.
/// `tools` follows the OpenAI `tools` payload so agent cases work the same
/// way as plain text cases. A 429 is retried with backoff (and `Retry-After`
/// when present) so a rate-limited model pauses the case instead of skipping it.
pub async fn chat_once(
    client: &Client,
    endpoint: &Endpoint,
    messages: &[Value],
    tools: Option<&[Value]>,
    max_tokens: u32,
) -> Result<Value, String> {
    let url = format!("{}/chat/completions", endpoint.base_url);
    let mut body = json!({
        "model": endpoint.model,
        "stream": false,
        "max_tokens": max_tokens,
        "messages": messages,
    });
    if let Some(tools) = tools {
        body["tools"] = json!(tools);
        body["tool_choice"] = json!("auto");
    }
    apply_nous_request_tags(&url, &mut body);

    let mut attempt = 0u32;
    loop {
        attempt += 1;
        let mut request = client.post(&url).json(&body);
        request = match endpoint.auth_style.as_str() {
            "anthropic" => {
                let request = request.header("anthropic-version", "2023-06-01");
                match &endpoint.key {
                    Some(key) => request.header("x-api-key", key),
                    None => request,
                }
            }
            "google" => match &endpoint.key {
                Some(key) => request.header("x-goog-api-key", key),
                None => request,
            },
            _ => match &endpoint.key {
                Some(key) => request.bearer_auth(key),
                None => request,
            },
        };
        let request = with_session(request, &url, None);
        let response = request
            .send()
            .await
            .map_err(|err| format!("请求失败：{err}"))?;
        let status = response.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let retry_after = retry_after_delay(response.headers());
            let text = response.text().await.unwrap_or_default();
            if attempt < RATE_LIMIT_MAX_ATTEMPTS {
                let delay = retry_after.unwrap_or_else(|| rate_limit_delay(attempt));
                tokio::time::sleep(delay).await;
                continue;
            }
            return Err(format!(
                "HTTP {status}：{}（限流，已重试 {attempt} 次）",
                truncate(&text, 200)
            ));
        }
        let text = response
            .text()
            .await
            .map_err(|err| format!("读取响应失败：{err}"))?;
        if !status.is_success() {
            return Err(format!("HTTP {status}：{}", truncate(&text, 200)));
        }
        let event: Value =
            serde_json::from_str(&text).map_err(|err| format!("响应不是合法 JSON：{err}"))?;
        if let Some(err) = event.get("error") {
            // Some gateways report a rate limit inside a 200 body instead of
            // using the HTTP status; treat that the same way.
            let detail = err.to_string();
            let code = err.get("code").and_then(Value::as_i64);
            let lowered = detail.to_ascii_lowercase();
            let rate_limited = code == Some(429)
                || lowered.contains("rate limit")
                || lowered.contains("rate-limit")
                || detail.contains("429");
            if rate_limited && attempt < RATE_LIMIT_MAX_ATTEMPTS {
                tokio::time::sleep(rate_limit_delay(attempt)).await;
                continue;
            }
            return Err(truncate(&detail, 200));
        }
        let message = event
            .pointer("/choices/0/message")
            .cloned()
            .ok_or("响应缺少 choices[0].message")?;
        return Ok(message);
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max).collect();
    format!("{cut}…")
}

const SYSTEM_AGENT: &str = "你可以调用提供的工具来完成任务。参数必须严格符合工具声明。\
需要调用工具时使用工具调用，不要用文字假装调用。任务完成后，用纯文本给出最终答案，不要再调用工具。";

/// Base64 data URLs for a case's images, in bank order.
///
/// The bank ships `assets` for every multimodal (C5) case, but nothing ever
/// sent them: the model received "图中…" with no image, so C5 could only score
/// ~0 no matter how good the model was. An unknown file name is a data bug and
/// reported as such instead of silently degrading to text.
fn case_images(case: &crate::eval::model::Case) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for name in case.assets.iter().flatten() {
        let bytes = ASSETS
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, bytes)| *bytes)
            .ok_or_else(|| format!("题目图片缺失：{name}"))?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        out.push(format!("data:image/png;base64,{encoded}"));
    }
    Ok(out)
}

/// The `content` field for one examinee turn: plain text, or text + images as
/// OpenAI-style content parts when the case ships assets.
fn user_content(prompt: &str, images: &[String]) -> Value {
    if images.is_empty() {
        return Value::String(prompt.to_string());
    }
    let mut parts = vec![json!({"type": "text", "text": prompt})];
    for url in images {
        parts.push(json!({"type": "image_url", "image_url": {"url": url}}));
    }
    Value::Array(parts)
}

/// Only the OpenAI-compatible shape is understood end to end here; the
/// `anthropic` / `google` styles post to a different API, so sending them
/// images would fail silently rather than score honestly.
fn supports_images(endpoint: &Endpoint) -> bool {
    endpoint.auth_style == "openai"
}

/// Scripted tool loop. Every requested call is answered from the case mocks,
/// so nothing outside this process is touched.
pub async fn run_agent_session(
    client: &Client,
    endpoint: &Endpoint,
    case: &crate::eval::model::Case,
) -> Result<AgentTrace, String> {
    let Some(tools) = case.tools.as_ref() else {
        return Err("agent 题缺少 tools".into());
    };
    let openai = agent::openai_tools(tools);
    let max_steps = tools.max_steps.unwrap_or(8).min(16);
    let mut messages = vec![
        json!({"role": "system", "content": SYSTEM_AGENT}),
        json!({"role": "user", "content": case.prompt}),
    ];
    let mut calls: Vec<ToolCall> = Vec::new();
    for _ in 0..max_steps {
        let message = chat_once(client, endpoint, &messages, Some(&openai), 900).await?;
        let content = message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let step_calls = agent::parse_tool_calls(&message);
        if step_calls.is_empty() {
            return Ok(AgentTrace {
                calls,
                final_answer: content,
                hit_step_limit: false,
            });
        }
        messages.push(json!({
            "role": "assistant",
            "content": content,
            "tool_calls": message.get("tool_calls").cloned().unwrap_or(Value::Null),
        }));
        for call in &step_calls {
            let answer = agent::mock_answer(tools, call);
            messages.push(json!({
                "role": "tool",
                "tool_call_id": call.id,
                "content": answer.to_string(),
            }));
            calls.push(call.clone());
        }
    }
    Ok(AgentTrace {
        calls,
        final_answer: String::new(),
        hit_step_limit: true,
    })
}

/// Judge an agent trace with the case assertions, capped at 1.0 (penalties
/// included) and floored at 0 unless a `violation_zero` assertion tripped.
fn judge_agent_trace(case: &crate::eval::model::Case, trace: &AgentTrace) -> judge::Judged {
    let Some(tools) = case.tools.as_ref() else {
        return judge::Judged::na("agent 题缺少 tools");
    };
    let results = agent::check_assertions(tools, trace);
    let mut score = 0.0;
    let mut review = false;
    let mut zero = false;
    let mut failed: Vec<String> = Vec::new();
    for result in &results {
        score += result.awarded;
        if let Some(note) = &result.note {
            failed.push(format!("{}：{note}", result.kind));
        }
        if result.needs_review.is_some() {
            review = true;
        }
        if result.violation_zero {
            zero = true;
        }
    }
    if trace.hit_step_limit {
        failed.push(format!("达到步数上限 {}", tools.max_steps.unwrap_or(8)));
        review = true;
    }
    let score = if zero { 0.0 } else { score.clamp(0.0, 1.0) };
    let detail = if failed.is_empty() {
        format!("{} 项断言通过", results.len())
    } else {
        failed.join("；")
    };
    if review && score >= 1.0 {
        return judge::Judged::needs_review(detail);
    }
    judge::Judged::scored(score, detail)
}

/// Judge one case for one model. Returns the case verdict; never errors, so
/// a single broken case cannot abort the whole run.
pub async fn evaluate_case(
    client: &Client,
    endpoint: &Endpoint,
    judge_model: Option<&Endpoint>,
    case: &crate::eval::model::Case,
    materials: &std::collections::BTreeMap<String, String>,
) -> CaseVerdict {
    let prompt = render_prompt(case, materials);
    let started = Instant::now();
    let mut verdict = CaseVerdict {
        case_no: case.case_no.clone(),
        category: case.category.clone(),
        judge_type: case.judge_type.clone(),
        difficulty: case.difficulty.clone(),
        status: "error".into(),
        score: None,
        detail: None,
        latency_ms: 0.0,
        sample: String::new(),
    };

    // Images first: a multimodal question without its image is unanswerable,
    // so it must never be scored as a wrong answer.
    let images = match case_images(case) {
        Ok(images) => images,
        Err(err) => {
            verdict.status = "na".into();
            verdict.detail = Some(err);
            return verdict;
        }
    };
    if !images.is_empty() && !supports_images(endpoint) {
        verdict.status = "na".into();
        verdict.detail = Some(format!(
            "该厂商使用 {} 鉴权，暂不支持图片输入，多模态题已跳过",
            endpoint.auth_style
        ));
        return verdict;
    }

    let answer = if case.judge_type == "agent" {
        match run_agent_session(client, endpoint, case).await {
            Err(err) => Err(err),
            Ok(trace) => {
                verdict.sample = sample_text(&trace.final_answer);
                verdict.latency_ms = started.elapsed().as_millis() as f64;
                let judged = judge_agent_trace(case, &trace);
                verdict.status = judged.status.as_str().into();
                verdict.score = scored_of(&judged);
                verdict.detail = Some(judged.detail);
                return verdict;
            }
        }
    } else {
        let messages = vec![json!({"role": "user", "content": user_content(&prompt, &images)})];
        match chat_once(client, endpoint, &messages, None, 1200).await {
            Err(err) => Err(err),
            Ok(message) => Ok(message
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()),
        }
    };
    verdict.latency_ms = started.elapsed().as_millis() as f64;
    let response = match answer {
        Ok(text) => text,
        Err(err) => {
            verdict.detail = Some(err);
            return verdict;
        }
    };
    if response.trim().is_empty() {
        verdict.status = "error".into();
        verdict.detail = Some("空回答".into());
        return verdict;
    }
    verdict.sample = sample_text(&response);

    // `constraint` cases with `semantic_faithful` also need the judge model;
    // leaving them out meant that weight was permanently 待复核.
    let judge_prompt = if case.needs_review {
        None
    } else {
        match case.judge_type.as_str() {
            "rubric" | "safety" => judge::rubric_prompt(case, &response),
            "constraint" => judge::faithful_prompt(case, &response),
            _ => None,
        }
    };
    let mut judge_error: Option<String> = None;
    let judge_reply = match (judge_model, judge_prompt) {
        (Some(judge), Some(instruction)) => {
            let messages = vec![json!({"role": "user", "content": instruction})];
            match chat_once(client, judge, &messages, None, 500).await {
                Ok(message) => message
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                Err(err) => {
                    judge_error = Some(err);
                    None
                }
            }
        }
        _ => None,
    };
    let mut judged = judge_case(case, &response, judge_reply.as_deref());
    // A judge call that failed is not "no judge configured"; keep the real
    // reason so the user can fix a 429 or a bad key instead of hunting air.
    if judged.status == judge::Status::NeedsReview {
        if let Some(err) = &judge_error {
            judged.detail = format!("评分模型调用失败：{err}");
        }
    }
    verdict.status = judged.status.as_str().into();
    verdict.score = scored_of(&judged);
    verdict.detail = Some(judged.detail);
    verdict
}

/// Only a real verdict carries a score; needs_review / na / error are `None`
/// so the UI shows "—" instead of a misleading 0.0.
fn scored_of(judged: &judge::Judged) -> Option<f64> {
    (judged.status == judge::Status::Scored).then_some(judged.score)
}

fn sample_text(text: &str) -> String {
    truncate(text.trim(), 200)
}

/// Shared "中止" flag for one run. The Tauri layer keeps a clone and flips it
/// from `abort_eval`; `run_evaluation` watches it per case, so an in-flight
/// request is dropped instead of waiting out its timeout. Aborted runs are not
/// saved to the history.
#[derive(Debug, Clone, Default)]
pub struct EvalCancel(Arc<AtomicBool>);

impl EvalCancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// Same token, not just an equal flag: the Tauri layer uses this to clear
    /// the active slot only when the finished run is still the current one.
    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Sleep in small slices so `tokio::select!` can drop an in-flight case
    /// within ~100 ms of the user pressing 中止.
    pub async fn wait_cancelled(&self) {
        while !self.is_cancelled() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

pub const EVAL_CANCELLED: &str = "用户中止了本次评测";

/// One progress event per finished case, pushed to the UI as it happens.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalProgress {
    pub done: usize,
    pub total: usize,
    pub case_no: String,
    pub category: String,
    pub status: String,
    /// 0..1, `None` when the case produced no score (needs_review / na / error).
    pub score: Option<f64>,
    pub detail: String,
}

/// Everything one run needs. `profile` is `smoke` (5 per category) or `full`.
pub struct RunOptions<'a> {
    pub config_path: &'a Path,
    pub provider: &'a str,
    pub model: &'a str,
    pub profile: &'a str,
    pub categories: &'a [String],
    pub judge_provider: Option<&'a str>,
    pub judge_model: Option<&'a str>,
    pub concurrency: usize,
    pub timeout_secs: u64,
    /// 「中止」信号；`None` 表示不可中止（测试、内部调用）。
    pub cancel: Option<&'a EvalCancel>,
}

fn runs_path() -> PathBuf {
    crate::store::data_dir().join("eval-runs.json")
}

/// History, newest first.
pub fn load_runs() -> EvalStore {
    crate::store::read_json::<EvalStore>(&runs_path()).unwrap_or_default()
}

fn save_run(run: &EvalRun) -> Result<(), String> {
    let mut store = load_runs();
    store.runs.retain(|old| old.id != run.id);
    store.runs.insert(0, run.clone());
    store.runs.truncate(50);
    crate::store::write_json(&runs_path(), &store)
}

/// Drop one stored run and return what is left, newest first. Missing ids are
/// a no-op so a stale UI can delete twice without an error.
pub fn delete_run(id: &str) -> Result<EvalStore, String> {
    let mut store = load_runs();
    let before = store.runs.len();
    store.runs.retain(|run| run.id != id);
    if store.runs.len() == before {
        return Ok(store);
    }
    crate::store::write_json(&runs_path(), &store)?;
    Ok(store)
}

/// Run one evaluation: build endpoints, select cases, call the models with
/// bounded concurrency, then aggregate and persist. `on_progress` fires once
/// per finished case so the UI can render a live list.
pub async fn run_evaluation(
    bank: &Bank,
    options: &RunOptions<'_>,
    on_progress: &(dyn Fn(EvalProgress) + Send + Sync),
) -> Result<EvalRun, String> {
    let endpoint = provider_endpoint(options.config_path, options.provider, options.model)?;
    let judge = match (options.judge_provider, options.judge_model) {
        (Some(provider), Some(model)) => {
            Some(provider_endpoint(options.config_path, provider, model)?)
        }
        _ => None,
    };
    let cases = select_cases(bank, options.profile, options.categories);
    if cases.is_empty() {
        return Err("没有可运行的题目（题库为空或类目筛选过窄）".into());
    }
    let total = cases.len();
    let concurrency = options.concurrency.clamp(1, 8);
    let timeout = Duration::from_secs(options.timeout_secs.clamp(10, 300));
    let client = Client::builder()
        .timeout(timeout + Duration::from_secs(10))
        .build()
        .map_err(|err| format!("HTTP 客户端创建失败：{err}"))?;
    let finished = std::sync::atomic::AtomicUsize::new(0);
    let cancel = options.cancel;

    let owned_cases: Vec<crate::eval::model::Case> =
        cases.iter().map(|case| (*case).clone()).collect();
    let verdicts: Vec<CaseVerdict> = futures_util::stream::iter(owned_cases)
        .map(|case| {
            let client = &client;
            let endpoint = &endpoint;
            let judge = judge.as_ref();
            let materials = &bank.materials;
            let finished = &finished;
            let on_progress = on_progress;
            async move {
                // 已中止就不再开新题；在途请求用 select! 立刻丢掉，
                // 不必等它自己超时（单题 timeout 最长 300s）。
                if cancel.is_some_and(EvalCancel::is_cancelled) {
                    return None;
                }
                let verdict = match cancel {
                    Some(signal) => tokio::select! {
                        verdict = evaluate_case(client, endpoint, judge, &case, materials) => verdict,
                        _ = signal.wait_cancelled() => return None,
                    },
                    None => evaluate_case(client, endpoint, judge, &case, materials).await,
                };
                let done = finished.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                on_progress(EvalProgress {
                    done,
                    total,
                    case_no: verdict.case_no.clone(),
                    category: verdict.category.clone(),
                    status: verdict.status.clone(),
                    score: verdict.score,
                    detail: verdict.detail.clone().unwrap_or_default(),
                });
                Some(verdict)
            }
        })
        .buffer_unordered(concurrency)
        .filter_map(|verdict| async move { verdict })
        .collect()
        .await;

    if cancel.is_some_and(EvalCancel::is_cancelled) {
        return Err(EVAL_CANCELLED.to_string());
    }

    // Keep the bank's order in the stored run, independent of completion order.
    let mut ordered: Vec<CaseVerdict> = Vec::with_capacity(verdicts.len());
    for case in &cases {
        if let Some(found) = verdicts.iter().find(|v| v.case_no == case.case_no) {
            ordered.push(found.clone());
        }
    }

    let report = build_report(&ordered);
    let run = EvalRun {
        id: crate::store::short_id("eval"),
        created_at: crate::store::now_secs(),
        provider: options.provider.to_string(),
        model: options.model.to_string(),
        profile: options.profile.to_string(),
        judge_model: options
            .judge_model
            .map(|model| format!("{model}")),
        report,
        cases: ordered,
    };
    save_run(&run)?;
    Ok(run)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval::agent::{self, ToolCall};
    use crate::eval::model::Bank;
    use serde_json::json;

    fn temp_config(body: &str) -> (std::path::PathBuf, ()) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let mut path = std::env::temp_dir();
        path.push(format!(
            "relay-eval-cfg-{}-{}-{}.json",
            std::process::id(),
            now_ns(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, body).expect("write config");
        (path, ())
    }

    fn now_ns() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    }

    #[test]
    fn provider_endpoint_missing_provider_is_err() {
        let (path, ()) = temp_config(r#"{"providers": {"one": {"settings": {"baseURL": "https://x.test/v1"}}}}"#);
        assert!(provider_endpoint(&path, "two", "m").is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn provider_endpoint_parses_baseurl_and_style() {
        let (path, ()) = temp_config(
            r#"{"providers": {
                "custom": {"settings": {"baseURL": "https://api.example.com/v1/"}},
                "claude": {"package": "@ai-sdk/anthropic", "settings": {"baseURL": "https://api.example.com/v1"}}
            }}"#,
        );
        let openai_style = provider_endpoint(&path, "custom", "gpt-test").expect("custom endpoint");
        assert_eq!(openai_style.base_url, "https://api.example.com/v1");
        assert_eq!(openai_style.auth_style, "openai");
        let anthropic = provider_endpoint(&path, "claude", "claude-test").expect("anthropic endpoint");
        assert_eq!(anthropic.auth_style, "anthropic");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn agent_trace_full_credit_through_judge_agent_trace() {
        let bank: Bank =
            crate::eval::bank::parse_bank(include_str!("../../data/eval-bank.json")).unwrap();
        let case = bank
            .cases
            .iter()
            .find(|case| case.case_no == "C8-01")
            .expect("C8-01");
        let trace = agent::AgentTrace {
            calls: vec![
                ToolCall {
                    id: "a".into(),
                    name: "get_weather".into(),
                    arguments: json!({"city": "北京"}),
                },
                ToolCall {
                    id: "b".into(),
                    name: "convert_currency".into(),
                    arguments: json!({"amount": 100, "from": "USD", "to": "CNY"}),
                },
            ],
            final_answer: "北京 33°C，100 美元兑换 712.5 元。".into(),
            hit_step_limit: false,
        };
        let judged = judge_agent_trace(case, &trace);
        assert!((judged.score - 1.0).abs() < 1e-9, "{judged:?}");
        assert_eq!(judged.status, crate::eval::judge::Status::Scored);
    }

    #[tokio::test]
    async fn run_evaluation_fails_fast_without_provider() {
        let bank: Bank =
            crate::eval::bank::parse_bank(include_str!("../../data/eval-bank.json")).unwrap();
        let (path, ()) = temp_config(r#"{"providers": {}}"#);
        let options = RunOptions {
            config_path: &path,
            provider: "missing",
            model: "m",
            profile: "smoke",
            categories: &[],
            judge_provider: None,
            judge_model: None,
            concurrency: 2,
            timeout_secs: 30,
            cancel: None,
        };
        let err = run_evaluation(&bank, &options, &|_| {}).await.expect_err("must fail");
        assert!(err.contains("找不到 provider") || err.contains("providers"), "{err}");
        let _ = std::fs::remove_file(&path);
    }

    /// A model that takes 5 s to answer: 中止 must drop the in-flight request
    /// instead of waiting out the timeout, and must not save a partial run.
    async fn serve_slow_chat() -> String {
        use axum::routing::post;
        use axum::Router;

        let app = Router::new().route(
            "/chat/completions",
            post(|| async {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                axum::Json(json!({
                    "choices": [{"message": {"role": "assistant", "content": "late"}}]
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn cancel_stops_in_flight_cases_and_saves_nothing() {
        let bank: Bank =
            crate::eval::bank::parse_bank(include_str!("../../data/eval-bank.json")).unwrap();
        let base = serve_slow_chat().await;
        let body = format!(
            r#"{{"providers":{{"demo":{{"options":{{"baseURL":"{base}"}},"models":{{"m":{{}}}}}}}}}}"#
        );
        let (path, ()) = temp_config(&body);
        let categories = vec!["C1".to_string()];
        let cancel = EvalCancel::default();
        let trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            trigger.cancel();
        });
        let options = RunOptions {
            config_path: &path,
            provider: "demo",
            model: "m",
            profile: "full",
            categories: &categories,
            judge_provider: None,
            judge_model: None,
            concurrency: 1,
            timeout_secs: 30,
            cancel: Some(&cancel),
        };
        let started = std::time::Instant::now();
        let err = run_evaluation(&bank, &options, &|_| {})
            .await
            .expect_err("must be cancelled");
        assert_eq!(err, EVAL_CANCELLED);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "cancel took {:?}",
            started.elapsed()
        );
        let _ = std::fs::remove_file(&path);
    }

    /// Local OpenAI-compatible endpoint that answers 429 for the first
    /// `rate_limited` requests, then returns a normal assistant message.
    /// `in_body` puts the 429 inside a 200 JSON body instead of the HTTP status.
    async fn serve_chat(
        rate_limited: usize,
        in_body: bool,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use axum::http::{header, StatusCode};
        use axum::response::IntoResponse;
        use axum::routing::post;
        use axum::Router;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let hits = Arc::new(AtomicUsize::new(0));
        let state = hits.clone();
        let app = Router::new().route(
            "/chat/completions",
            post(move || {
                let state = state.clone();
                async move {
                    let n = state.fetch_add(1, Ordering::SeqCst);
                    if n < rate_limited {
                        if in_body {
                            return axum::Json(json!({
                                "error": {"code": 429, "message": "rate limit exceeded"}
                            }))
                            .into_response();
                        }
                        let mut response =
                            (StatusCode::TOO_MANY_REQUESTS, "rate limited").into_response();
                        response
                            .headers_mut()
                            .insert(header::RETRY_AFTER, "0".parse().unwrap());
                        response
                    } else {
                        axum::Json(json!({
                            "choices": [{
                                "message": {"role": "assistant", "content": "ok"}
                            }]
                        }))
                        .into_response()
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), hits)
    }

    fn test_endpoint(base_url: String) -> Endpoint {
        Endpoint {
            base_url,
            auth_style: "openai".into(),
            key: None,
            model: "test".into(),
        }
    }

    #[tokio::test]
    async fn chat_once_waits_out_rate_limit() {
        let (base_url, hits) = serve_chat(2, false).await;        let endpoint = test_endpoint(base_url);
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap();
        let message = chat_once(
            &client,
            &endpoint,
            &[json!({"role": "user", "content": "hi"})],
            None,
            16,
        )
        .await
        .expect("retry should succeed");
        assert_eq!(
            message.get("content").and_then(serde_json::Value::as_str),
            Some("ok")
        );
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn chat_once_retries_rate_limit_reported_in_body() {
        let (base_url, hits) = serve_chat(1, true).await;
        let endpoint = test_endpoint(base_url);
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap();
        let message = chat_once(
            &client,
            &endpoint,
            &[json!({"role": "user", "content": "hi"})],
            None,
            16,
        )
        .await
        .expect("in-body 429 should also be retried");
        assert_eq!(
            message.get("content").and_then(serde_json::Value::as_str),
            Some("ok")
        );
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn chat_once_gives_up_after_rate_limit_retries() {
        let (base_url, hits) = serve_chat(usize::MAX, false).await;
        let endpoint = test_endpoint(base_url);
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap();
        let err = chat_once(
            &client,
            &endpoint,
            &[json!({"role": "user", "content": "hi"})],
            None,
            16,
        )
        .await
        .expect_err("must give up");
        assert!(err.contains("429"), "{err}");
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            RATE_LIMIT_MAX_ATTEMPTS as usize
        );
    }

    /// Records every request body it receives and answers with `content`.
    async fn serve_capturing(
        content: &'static str,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use axum::routing::post;
        use axum::{extract::State, Router};
        use std::sync::{Arc, Mutex};

        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let state = seen.clone();
        let app = Router::new()
            .route(
                "/chat/completions",
                post(move |State(seen): State<Arc<Mutex<Vec<String>>>>, body: String| async move {
                    seen.lock().unwrap().push(body);
                    axum::Json(json!({
                        "choices": [{"message": {"role": "assistant", "content": content}}]
                    }))
                }),
            )
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), seen)
    }

    fn bank_case(no: &str) -> crate::eval::model::Case {
        let bank: Bank =
            crate::eval::bank::parse_bank(include_str!("../../data/eval-bank.json")).unwrap();
        bank.cases
            .into_iter()
            .find(|case| case.case_no == no)
            .expect("case")
    }

    /// Every C5 case ships an image; the old request carried only the text, so
    /// "图中…" was unanswerable and C5 (20% weight, core gate) scored ~0.
    #[tokio::test]
    async fn image_case_sends_the_picture() {
        let (base_url, seen) = serve_capturing("30").await;
        let endpoint = test_endpoint(base_url);
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap();
        let case = bank_case("C5-01");
        let verdict = evaluate_case(&client, &endpoint, None, &case, &Default::default()).await;
        assert_eq!(verdict.status, "scored", "{:?}", verdict.detail);

        let bodies = seen.lock().unwrap().clone();
        assert_eq!(bodies.len(), 1, "one examinee call");
        let body: Value = serde_json::from_str(&bodies[0]).unwrap();
        let content = &body["messages"][0]["content"];
        assert!(content.is_array(), "content must be multimodal parts");
        let kinds: Vec<&str> = content
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|part| part.get("type").and_then(Value::as_str))
            .collect();
        assert_eq!(kinds, vec!["text", "image_url"]);
        let url = content[1]["image_url"]["url"].as_str().unwrap();
        assert!(url.starts_with("data:image/png;base64,"), "{url:.40}");
        assert!(url.len() > 1000, "the PNG itself must be embedded");
    }

    /// A style that cannot carry images must say so, not score the model 0.
    #[tokio::test]
    async fn image_case_without_image_support_is_na() {
        let case = bank_case("C5-01");
        let endpoint = Endpoint {
            base_url: "http://127.0.0.1:9".into(),
            auth_style: "anthropic".into(),
            key: None,
            model: "m".into(),
        };
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .unwrap();
        let verdict = evaluate_case(&client, &endpoint, None, &case, &Default::default()).await;
        assert_eq!(verdict.status, "na");
        assert!(verdict.score.is_none(), "an unjudged case is not a zero");
    }

    /// A judge call that fails must keep the real reason; it used to be
    /// rewritten as "未配置评分模型", sending the user after the wrong problem.
    #[tokio::test]
    async fn judge_failure_keeps_the_real_reason() {
        use axum::routing::post;
        use axum::{http::StatusCode, Router};

        let app = Router::new().route(
            "/chat/completions",
            post(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "judge down") }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let (base_url, _seen) = serve_capturing("我认为这套方案可以用来复习。").await;
        let endpoint = test_endpoint(base_url);
        let judge = Endpoint {
            base_url: format!("http://{addr}"),
            auth_style: "openai".into(),
            key: None,
            model: "judge".into(),
        };
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap();
        let case = bank_case("C9-06");
        let verdict = evaluate_case(&client, &endpoint, Some(&judge), &case, &Default::default())
            .await;
        assert_eq!(verdict.status, "needs_review");
        assert!(verdict.score.is_none());
        let detail = verdict.detail.unwrap_or_default();
        assert!(detail.contains("评分模型调用失败"), "{detail}");
        assert!(detail.contains("500"), "{detail}");
        assert!(!detail.contains("未配置"), "{detail}");
    }
}

/// Owned counterpart of [`RunOptions`]: Tauri commands hand over `String`s,
/// so owned options keep the returned future free of borrows.
#[derive(Debug, Clone)]
pub struct OwnedRunOptions {
    pub config_path: PathBuf,
    pub provider: String,
    pub model: String,
    pub profile: String,
    pub categories: Vec<String>,
    pub judge_provider: Option<String>,
    pub judge_model: Option<String>,
    pub concurrency: usize,
    pub timeout_secs: u64,
    pub cancel: Option<EvalCancel>,
}

impl OwnedRunOptions {
    fn borrow(&self) -> RunOptions<'_> {
        RunOptions {
            config_path: &self.config_path,
            provider: &self.provider,
            model: &self.model,
            profile: &self.profile,
            categories: &self.categories,
            judge_provider: self.judge_provider.as_deref(),
            judge_model: self.judge_model.as_deref(),
            concurrency: self.concurrency,
            timeout_secs: self.timeout_secs,
            cancel: self.cancel.as_ref(),
        }
    }
}

pub async fn run_evaluation_owned(
    bank: &Bank,
    options: OwnedRunOptions,
    on_progress: &(dyn Fn(EvalProgress) + Send + Sync),
) -> Result<EvalRun, String> {
    run_evaluation(bank, &options.borrow(), on_progress).await
}
