//! Run a scoring-bank question against one model and persist the measured
//! throughput (ttft / cps / ok) so the operational score reflects real tests.

use crate::agent_http::{apply_nous_request_tags, with_session};
use crate::scoring::{save_measured_throughput, Question};
use crate::secrets::resolve_for_provider;
use jsonc_parser::parse_to_serde_value;
use serde::Serialize;
use serde_json::{json, Value};
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeasuredOutcome {
    pub model_key: String,
    pub ok: bool,
    /// Time to first streamed chunk, in ms.
    pub ttft_ms: f64,
    /// Total request duration, in ms.
    pub total_ms: f64,
    /// Characters per second over the generated text.
    pub cps: f64,
    pub tokens: Option<u64>,
    pub sample: String,
    pub error: Option<String>,
}

const MAX_SAMPLE_CHARS: usize = 400;

/// Run one question against one model with a streaming completion and save the
/// measured throughput into the scorebook.
pub async fn run_measured_question(
    config_path: &Path,
    provider_id: &str,
    model_key: &str,
    question: &Question,
) -> Result<MeasuredOutcome, String> {
    let (base_url, auth_style, key) = provider_http_info(config_path, provider_id)?;

    let outcome = run_stream(
        &base_url,
        &auth_style,
        key.as_deref(),
        model_key,
        &question.prompt,
    )
    .await;

    // Persist the throughput sample keyed `provider/modelKey` so the speed
    // score picks it up via lookup_variants.
    let save_key = format!("{provider_id}/{model_key}");
    let _ = save_measured_throughput(
        &save_key,
        if outcome.ok {
            Some(outcome.ttft_ms)
        } else {
            None
        },
        if outcome.ok { Some(outcome.cps) } else { None },
        outcome.ok,
    );

    Ok(outcome)
}

/// Resolve a provider's chat endpoint details from the live OpenCode config:
/// trimmed baseURL, auth style (`openai` | `anthropic` | `google`) and the
/// stored credential (if any).
fn provider_http_info(
    config_path: &Path,
    provider_id: &str,
) -> Result<(String, String, Option<String>), String> {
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
    let settings = provider
        .get("settings")
        .or_else(|| provider.get("options"))
        .and_then(Value::as_object);
    let base_url = settings
        .and_then(|c| c.get("baseURL").or_else(|| c.get("baseUrl")))
        .and_then(Value::as_str)
        .ok_or("该 provider 没有 settings.baseURL")?
        .trim_end_matches('/')
        .to_string();
    let package = provider
        .get("package")
        .or_else(|| provider.get("npm"))
        .and_then(Value::as_str);

    let auth_style = if package.map(|p| p.contains("anthropic")).unwrap_or(false)
        || base_url.contains("anthropic")
    {
        "anthropic"
    } else if package.map(|p| p.contains("google")).unwrap_or(false)
        || base_url.contains("googleapis")
    {
        "google"
    } else {
        "openai"
    };

    let credential = resolve_for_provider(config_path, provider_id);
    let key = match &credential {
        crate::secrets::Credential {
            secret: Some(secret),
            ..
        } => Some(secret.clone()),
        _ => None,
    };
    Ok((base_url, auth_style.to_string(), key))
}

/// Quick calibration ping for one anchor model: one fixed prompt, streaming,
/// saves the measured throughput so the speed score refreshes.
pub async fn run_anchor_check(
    config_path: &Path,
    provider_id: &str,
    model_key: &str,
) -> Result<MeasuredOutcome, String> {
    let question = Question {
        dimension: "综合".into(),
        prompt: "用一句话说明快速排序的核心思想。".into(),
        check: None,
        enabled: true,
        note: None,
    };
    run_measured_question(config_path, provider_id, model_key, &question).await
}

/// Ask one configured model to draft questions for the custom bank. Returns
/// parsed questions (dimension preset, enabled by default).
pub async fn generate_bank_questions(
    config_path: &Path,
    provider_id: &str,
    model_key: &str,
    dimension: &str,
    count: usize,
    topic: Option<&str>,
) -> Result<Vec<Question>, String> {
    let count = count.clamp(1, 10);
    let (base_url, auth_style, key) = provider_http_info(config_path, provider_id)?;

    let topic_line = match topic {
        Some(topic) if !topic.trim().is_empty() => {
            format!("主题方向：{}。", topic.trim())
        }
        _ => String::new(),
    };
    let instruction = format!(
        "你是在为模型评测题库出题。请生成 {count} 道「{dimension}」维度的中文测试题。{topic_line}\
每道题的题面 1~3 句、可独立作答，并给出一个判断回答是否切题的关键词 check\
（开放题可留空字符串）。严格输出 JSON 数组，格式：\
[{{\"prompt\":\"题面\",\"check\":\"关键词\"}}]，不要输出数组以外的任何内容。"
    );

    let reply = post_chat(
        &base_url,
        &auth_style,
        key.as_deref(),
        model_key,
        &instruction,
    )
    .await?;
    let questions = parse_question_batch(&reply, dimension);
    if questions.is_empty() {
        return Err("AI 未返回可解析的题目，请换一个模型或重试".into());
    }
    Ok(questions)
}

/// Non-streaming chat completion; returns the assistant message content.
async fn post_chat(
    base_url: &str,
    auth_style: &str,
    key: Option<&str>,
    model_key: &str,
    prompt: &str,
) -> Result<String, String> {
    let endpoint = format!("{base_url}/chat/completions");
    let mut body = json!({
        "model": model_key,
        "stream": false,
        "max_tokens": 1400,
        "temperature": 0.7,
        "messages": [{ "role": "user", "content": prompt }],
    });
    apply_nous_request_tags(&endpoint, &mut body);

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .user_agent(concat!("relay/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|err| format!("创建 HTTP 客户端失败：{err}"))?;

    let mut request = client.post(&endpoint).json(&body);
    request = match auth_style {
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
    };
    let request = with_session(request, &endpoint, None);

    let response = request
        .send()
        .await
        .map_err(|err| format!("请求失败：{err}"))?;
    let status = response.status();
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
        return Err(truncate(&err.to_string(), 200));
    }
    let content = event
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if content.is_empty() {
        return Err("模型未返回内容".into());
    }
    Ok(content)
}

/// Extract the JSON array of questions from a model reply, tolerating fences
/// and prose around it.
fn parse_question_batch(reply: &str, dimension: &str) -> Vec<Question> {
    let cleaned = reply.trim();
    let start = cleaned.find('[');
    let end = cleaned.rfind(']');
    let payload = match (start, end) {
        (Some(start), Some(end)) if end > start => &cleaned[start..=end],
        _ => cleaned,
    };
    let Ok(items) = serde_json::from_str::<Vec<Value>>(payload) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let prompt = item
                .get("prompt")
                .and_then(Value::as_str)?
                .trim()
                .to_string();
            if prompt.is_empty() {
                return None;
            }
            let check = item
                .get("check")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|check| !check.is_empty())
                .map(str::to_string);
            Some(Question {
                dimension: dimension.to_string(),
                prompt,
                check,
                enabled: true,
                note: Some("AI 生成".into()),
            })
        })
        .take(10)
        .collect()
}

async fn run_stream(
    base_url: &str,
    auth_style: &str,
    key: Option<&str>,
    model_key: &str,
    prompt: &str,
) -> MeasuredOutcome {
    let started = Instant::now();
    let endpoint = format!("{base_url}/chat/completions");
    let mut body = json!({
        "model": model_key,
        "stream": true,
        "max_tokens": 200,
        "messages": [{ "role": "user", "content": prompt }],
    });
    apply_nous_request_tags(&endpoint, &mut body);

    let client = match reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(90))
        .user_agent(concat!("relay/", env!("CARGO_PKG_VERSION")))
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            return MeasuredOutcome {
                model_key: model_key.to_string(),
                ok: false,
                ttft_ms: 0.0,
                total_ms: 0.0,
                cps: 0.0,
                tokens: None,
                sample: String::new(),
                error: Some(format!("创建 HTTP 客户端失败：{err}")),
            }
        }
    };

    let mut request = client.post(&endpoint).json(&body);
    request = match auth_style {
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
    };
    let request = with_session(request, &endpoint, None);

    let response = match request.send().await {
        Ok(response) => response,
        Err(err) => {
            return MeasuredOutcome {
                model_key: model_key.to_string(),
                ok: false,
                ttft_ms: 0.0,
                total_ms: started.elapsed().as_millis() as f64,
                cps: 0.0,
                tokens: None,
                sample: String::new(),
                error: Some(format!("请求失败：{err}")),
            }
        }
    };

    if !response.status().is_success() {
        let status = response.status();
        let mut body = String::new();
        let mut read = 0usize;
        let mut response = response;
        while let Ok(Some(chunk)) = response.chunk().await {
            if read + chunk.len() > 4096 {
                break;
            }
            body.push_str(&String::from_utf8_lossy(&chunk));
            read += chunk.len();
        }
        return MeasuredOutcome {
            model_key: model_key.to_string(),
            ok: false,
            ttft_ms: 0.0,
            total_ms: started.elapsed().as_millis() as f64,
            cps: 0.0,
            tokens: None,
            sample: String::new(),
            error: Some(format!("HTTP {status}：{}", truncate(&body, 200))),
        };
    }

    // Stream: measure TTFT on the first content chunk, accumulate text.
    let mut ttft: Option<f64> = None;
    let mut sample = String::new();
    let mut tokens: Option<u64> = None;
    let mut error_text: Option<String> = None;
    let mut response = response;
    while let Ok(Some(chunk)) = response.chunk().await {
        let text = String::from_utf8_lossy(&chunk);
        for line in text.lines() {
            let line = line.trim();
            let payload = if let Some(rest) = line.strip_prefix("data:") {
                rest.trim()
            } else if line.starts_with('{') {
                line
            } else {
                continue;
            };
            if payload == "[DONE]" {
                continue;
            }
            let Ok(event) = serde_json::from_str::<Value>(payload) else {
                continue;
            };
            if let Some(err) = event.get("error") {
                error_text = Some(truncate(&err.to_string(), 200));
                continue;
            }
            if let Some(usage) = event.get("usage") {
                tokens = usage.get("total_tokens").and_then(Value::as_u64);
            }
            let delta_text = event
                .pointer("/choices/0/delta/content")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !delta_text.is_empty() {
                if ttft.is_none() {
                    ttft = Some(started.elapsed().as_millis() as f64);
                }
                sample.push_str(delta_text);
                if sample.chars().count() > MAX_SAMPLE_CHARS {
                    break;
                }
            }
        }
        if sample.chars().count() > MAX_SAMPLE_CHARS {
            break;
        }
    }

    let total_ms = started.elapsed().as_millis() as f64;
    let ttft_ms = ttft.unwrap_or(total_ms);
    let chars = sample.chars().count() as f64;
    let secs = (total_ms / 1000.0).max(0.001);
    let cps = chars / secs;

    if let Some(err) = error_text {
        return MeasuredOutcome {
            model_key: model_key.to_string(),
            ok: false,
            ttft_ms,
            total_ms,
            cps,
            tokens,
            sample,
            error: Some(err),
        };
    }

    MeasuredOutcome {
        model_key: model_key.to_string(),
        ok: !sample.trim().is_empty(),
        ttft_ms,
        total_ms,
        cps,
        tokens,
        sample: truncate(&sample, MAX_SAMPLE_CHARS),
        error: if sample.trim().is_empty() {
            Some("模型未返回内容".into())
        } else {
            None
        },
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(max).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::parse_question_batch;

    #[test]
    fn parses_array_inside_fences_and_prose() {
        let reply = "好的，以下是题目：\n```json\n[\n  {\"prompt\": \"用一句话解释 Rust 的所有权。\", \"check\": \"所有权\"},\n  {\"prompt\": \"说明快速排序的核心思想。\", \"check\": \"\"}\n]\n```";
        let parsed = parse_question_batch(reply, "编程");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].dimension, "编程");
        assert_eq!(parsed[0].check.as_deref(), Some("所有权"));
        assert!(parsed[0].enabled);
        assert_eq!(parsed[1].check, None);
        assert_eq!(parsed[1].note.as_deref(), Some("AI 生成"));
    }

    #[test]
    fn drops_items_without_prompt() {
        let reply = "[{\"prompt\":\"\"},{\"prompt\":\"有效题面\",\"check\":\"关键词\"}]";
        let parsed = parse_question_batch(reply, "分析");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].prompt, "有效题面");
    }

    #[test]
    fn returns_empty_on_garbage() {
        assert!(parse_question_batch("完全不是 JSON", "综合").is_empty());
    }

    /// Live end-to-end draft against a configured provider. Run once with:
    /// `cargo test -p relay-core --ignored ai_generate_live -- --nocapture`
    /// Env: RELAY_LIVE_CONFIG (default ~/.config/opencode/opencode.jsonc),
    /// RELAY_LIVE_PROVIDER (default first provider), RELAY_LIVE_MODEL.
    #[tokio::test]
    #[ignore]
    async fn ai_generate_live() {
        let config = std::env::var("RELAY_LIVE_CONFIG").unwrap_or_else(|_| {
            format!(
                "{}/.config/opencode/opencode.jsonc",
                std::env::var("HOME").unwrap_or_default()
            )
        });
        let provider = std::env::var("RELAY_LIVE_PROVIDER").unwrap_or_else(|_| "sensenova".into());
        let model =
            std::env::var("RELAY_LIVE_MODEL").unwrap_or_else(|_| "deepseek-v4.1-flash".into());
        let questions = super::generate_bank_questions(
            std::path::Path::new(&config),
            &provider,
            &model,
            "编程",
            2,
            Some("Rust 所有权"),
        )
        .await
        .expect("generation failed");
        assert!(!questions.is_empty());
        for question in &questions {
            println!(
                "· [{}] {} (check: {:?})",
                question.dimension, question.prompt, question.check
            );
        }
    }
}
