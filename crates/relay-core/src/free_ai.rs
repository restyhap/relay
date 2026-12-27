//! AI-assisted free-model classification.
//!
//! Per-model probes are authoritative but slow, and a model without a `:free`
//! suffix is not necessarily paid. This pass asks the active chain (through the
//! local gateway) to classify the provider's models from the vendor's pricing
//! page and its own knowledge. Free verdicts are written as `cost 0` so the UI
//! can badge them; paid/unknown are reported only.

use crate::agent_http::apply_nous_request_tags;
use crate::provider::mark_verified_free;
use jsonc_parser::parse_to_serde_value;
use serde::Serialize;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiFreeReport {
    pub provider_id: String,
    pub judge: String,
    pub page: Option<String>,
    pub checked: usize,
    pub free: Vec<String>,
    pub paid: Vec<String>,
    pub unknown: Vec<String>,
    /// Raw judge reply when parsing failed (helps the user report the issue).
    pub raw: Option<String>,
}

struct ProviderInfo {
    id: String,
    name: String,
    base_url: String,
    /// (config key, display line with known cost)
    models: Vec<(String, String)>,
}

fn provider_info(config_path: &Path, provider_id: &str) -> Result<ProviderInfo, String> {
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let provider = root
        .get("providers")
        .or_else(|| root.get("provider"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(provider_id))
        .and_then(Value::as_object)
        .ok_or_else(|| format!("配置中没有厂商 `{provider_id}`"))?;
    let name = provider
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(provider_id)
        .to_string();
    let base_url = provider
        .get("settings")
        .or_else(|| provider.get("options"))
        .and_then(|settings| settings.get("baseURL").or_else(|| settings.get("baseUrl")))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let models = provider
        .get("models")
        .and_then(Value::as_object)
        .map(|models| {
            models
                .iter()
                .map(|(id, value)| {
                    let cost = value.get("cost");
                    let input = cost
                        .and_then(|cost| cost.get("input"))
                        .and_then(Value::as_f64);
                    let output = cost
                        .and_then(|cost| cost.get("output"))
                        .and_then(Value::as_f64);
                    let line = match (input, output) {
                        (Some(i), Some(o)) => {
                            format!("- {id} (known price: input ${i}/M, output ${o}/M)")
                        }
                        _ => format!("- {id} (price unknown)"),
                    };
                    (id.clone(), line)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok(ProviderInfo {
        id: provider_id.to_string(),
        name,
        base_url,
        models,
    })
}

/// Strip scripts/styles/tags and collapse whitespace; keep a readable excerpt.
pub fn page_text(html: &str, limit: usize) -> String {
    let remove_block = |pattern: &str, input: &str| -> String {
        match regex::Regex::new(pattern) {
            Ok(re) => re.replace_all(input, " ").into_owned(),
            Err(_) => input.to_string(),
        }
    };
    let without_scripts = remove_block(r"(?is)<script[^>]*>.*?</script>", html);
    let without_styles = remove_block(r"(?is)<style[^>]*>.*?</style>", &without_scripts);
    let text = match regex::Regex::new(r"(?s)<[^>]*>") {
        Ok(re) => re.replace_all(&without_styles, " ").into_owned(),
        Err(_) => without_styles,
    };
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(limit).collect()
}

async fn fetch_page(client: &reqwest::Client, url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    let response = client.get(parsed).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    if response.content_length().unwrap_or(0) > 4_000_000 {
        return None;
    }
    let html = response.text().await.ok()?;
    let excerpt = page_text(&html, 6000);
    if excerpt.chars().count() < 120 {
        None
    } else {
        Some(excerpt)
    }
}

/// Vendors whose pricing page is not reachable from the API host. Keeping a
/// tiny map is more reliable than guessing subdomains; custom providers can
/// also set the "docs" URL in their preset.
fn known_pricing_page(host: &str) -> Option<&'static str> {
    let host = host.to_ascii_lowercase();
    if host.contains("agnes-ai.cn") || host.contains("agnes-ai.com") {
        Some("https://wiki.agnes-ai.com/en/docs/pricing")
    } else {
        None
    }
}

fn candidate_pages(base_url: &str, docs: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(docs) = docs.map(str::trim).filter(|value| !value.is_empty()) {
        out.push(docs.to_string());
    }
    if let Ok(url) = reqwest::Url::parse(base_url) {
        if let Some(host) = url.host_str() {
            if let Some(page) = known_pricing_page(host) {
                out.push(page.to_string());
            }
            let origin = format!("{}://{}", url.scheme(), host);
            out.push(format!("{origin}/pricing"));
            out.push(format!("{origin}/"));
            // API hosts often live on an `api.` subdomain while pricing is on
            // the registrable domain.
            if let Some(parent) = host.strip_prefix("api.") {
                out.push(format!("{}://{parent}/pricing", url.scheme()));
                out.push(format!("{}://{parent}/", url.scheme()));
            }
        }
    }
    out
}

/// Parse the judge's JSON verdict and map ids back to the config keys
/// (case-insensitive). Unknown ids are ignored.
pub fn parse_free_verdict(
    reply: &str,
    model_ids: &[String],
) -> Option<(Vec<String>, Vec<String>, Vec<String>)> {
    let start = reply.find('{')?;
    let end = reply.rfind('}')?;
    let value: Value = serde_json::from_str(&reply[start..=end]).ok()?;
    let lookup: std::collections::HashMap<String, String> = model_ids
        .iter()
        .map(|id| (id.to_lowercase(), id.clone()))
        .collect();
    let collect = |key: &str| -> Vec<String> {
        value
            .get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .filter_map(|id| lookup.get(&id.trim().to_lowercase()).cloned())
                    .collect()
            })
            .unwrap_or_default()
    };
    let free = collect("free");
    let paid = collect("paid");
    let mut unknown = collect("unknown");
    for id in model_ids {
        if !free.contains(id) && !paid.contains(id) && !unknown.contains(id) {
            unknown.push(id.clone());
        }
    }
    Some((free, paid, unknown))
}

fn build_prompt(info: &ProviderInfo, page: Option<&str>) -> String {
    let models = info
        .models
        .iter()
        .map(|(_, line)| line.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let page = page.unwrap_or("(could not fetch the vendor page)");
    format!(
        "You are auditing model pricing for an OpenAI-compatible API provider.\n\
Provider: {name} (id: {id}); API base: {base}.\n\
Vendor page excerpt:\n{page}\n\n\
Models in the configuration:\n{models}\n\n\
Classify every model as:\n\
- free: normal API calls are currently charged $0 per token (a vendor's current $0 trial/limited-time price counts as free; one-off signup credits do NOT);\n\
- paid: per-token billing applies;\n\
- unknown: not enough information.\n\
Return JSON only, using the exact model ids above:\n\
{{\"free\":[],\"paid\":[],\"unknown\":[]}}",
        name = info.name,
        id = info.id,
        base = info.base_url,
        page = page,
        models = models,
    )
}

/// Ask the active chain (through the local gateway) to classify free models.
/// Free verdicts are written to the config as `cost 0`.
#[allow(clippy::too_many_arguments)]
pub async fn ai_classify_free(
    config_path: &Path,
    provider_id: &str,
    judge_base: &str,
    judge_key: Option<&str>,
    judge_model: &str,
    docs_url: Option<&str>,
) -> Result<AiFreeReport, String> {
    let info = provider_info(config_path, provider_id)?;
    if info.models.is_empty() {
        return Err("该厂商还没有模型，请先同步模型".into());
    }

    let page_client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(12))
        .user_agent(concat!("relay/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|err| format!("创建 HTTP 客户端失败：{err}"))?;
    let judge_client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(90))
        .user_agent(concat!("relay/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|err| format!("创建 HTTP 客户端失败：{err}"))?;

    let mut page: Option<String> = None;
    let mut page_url: Option<String> = None;
    for url in candidate_pages(&info.base_url, docs_url) {
        if let Some(text) = fetch_page(&page_client, &url).await {
            page = Some(text);
            page_url = Some(url);
            break;
        }
    }

    let prompt = build_prompt(&info, page.as_deref());
    let endpoint = format!("{}/chat/completions", judge_base.trim_end_matches('/'));
    let mut body = json!({
        "model": judge_model,
        "stream": false,
        "temperature": 0,
        "max_tokens": 900,
        "messages": [{ "role": "user", "content": prompt }],
    });
    apply_nous_request_tags(&endpoint, &mut body);
    let mut request = judge_client.post(&endpoint).json(&body);
    if let Some(key) = judge_key.filter(|key| !key.is_empty()) {
        request = request.bearer_auth(key);
    }
    let response = request
        .send()
        .await
        .map_err(|err| format!("AI 判定请求失败：{err}"))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!(
            "AI 判定失败：HTTP {status}：{}",
            text.chars().take(200).collect::<String>()
        ));
    }
    let value: Value =
        serde_json::from_str(&text).map_err(|err| format!("AI 判定响应解析失败：{err}"))?;
    let reply = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let ids: Vec<String> = info.models.iter().map(|(id, _)| id.clone()).collect();
    let Some((free, paid, unknown)) = parse_free_verdict(&reply, &ids) else {
        return Ok(AiFreeReport {
            provider_id: provider_id.to_string(),
            judge: judge_model.to_string(),
            page: page_url,
            checked: ids.len(),
            free: Vec::new(),
            paid: Vec::new(),
            unknown: ids,
            raw: Some(reply.chars().take(600).collect()),
        });
    };
    if !free.is_empty() {
        mark_verified_free(config_path, provider_id, &free)?;
    }
    Ok(AiFreeReport {
        provider_id: provider_id.to_string(),
        judge: judge_model.to_string(),
        page: page_url,
        checked: ids.len(),
        free,
        paid,
        unknown,
        raw: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_verdict_and_maps_case_insensitively() {
        let ids = vec!["Agnes-3.0-Flash".to_string(), "agnes-2.5-flash".to_string()];
        let (free, paid, unknown) = parse_free_verdict(
            "```json\n{\"free\":[\"agnes-3.0-flash\"],\"paid\":[\"agnes-2.5-flash\"],\"unknown\":[]}\n```",
            &ids,
        )
        .unwrap();
        assert_eq!(free, vec!["Agnes-3.0-Flash"]);
        assert_eq!(paid, vec!["agnes-2.5-flash"]);
        assert!(unknown.is_empty());
    }

    #[test]
    fn unlisted_models_are_unknown() {
        let ids = vec!["a".to_string(), "b".to_string()];
        let (_, _, unknown) = parse_free_verdict("{\"free\":[\"a\"]}", &ids).unwrap();
        assert_eq!(unknown, vec!["b"]);
    }

    #[test]
    fn strips_html_to_readable_text() {
        let html = "<html><head><style>.a{}</style><script>var x=1</script></head>\
<body><h1>Pricing</h1><p>Free models: agnes-3.0-flash</p></body></html>";
        let text = page_text(html, 1000);
        assert!(text.contains("Pricing"));
        assert!(text.contains("agnes-3.0-flash"));
        assert!(!text.contains("var x"));
        assert!(!text.contains("<p>"));
    }
}
