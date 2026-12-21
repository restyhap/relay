//! Optional models.dev catalog lookup.
//!
//! OpenCode's built-in provider catalog comes from models.dev. A config can
//! only disable models that it mentions, so models absent from the config still
//! show up in the TUI. This module supplies the full provider model list so
//! missing paid models can be written as `disabled: true` stubs.

use crate::store::{data_dir, now_secs, read_json, write_json};
use crate::types::ModelInfo;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

const URL: &str = "https://models.dev/api.json";
const TTL_SECS: u64 = 24 * 60 * 60;

#[derive(Debug, Serialize, Deserialize)]
struct Cache {
    fetched_at: u64,
    data: Value,
}

fn cache_path() -> PathBuf {
    data_dir().join("modelsdev.json")
}

async fn catalog() -> Result<Value, String> {
    let path = cache_path();
    let cached = read_json::<Cache>(&path);
    if let Some(cache) = &cached {
        if now_secs().saturating_sub(cache.fetched_at) < TTL_SECS {
            return Ok(cache.data.clone());
        }
    }

    let fetched = fetch().await;
    match fetched {
        Ok(data) => {
            let _ = write_json(
                &path,
                &Cache {
                    fetched_at: now_secs(),
                    data: data.clone(),
                },
            );
            Ok(data)
        }
        Err(err) => cached
            .map(|cache| cache.data)
            .ok_or_else(|| format!("获取 models.dev 目录失败：{err}")),
    }
}

async fn fetch() -> Result<Value, String> {
    let client = reqwest::Client::builder()
        .user_agent("Relay/0.1 (OpenCode config manager)")
        .build()
        .map_err(|err| format!("创建 HTTP 客户端失败：{err}"))?;
    let response = client
        .get(URL)
        .send()
        .await
        .map_err(|err| format!("请求 models.dev 失败：{err}"))?;
    if !response.status().is_success() {
        return Err(format!("models.dev 返回 {}", response.status()));
    }
    response
        .json::<Value>()
        .await
        .map_err(|err| format!("解析 models.dev 失败：{err}"))
}

fn as_u64(value: Option<&Value>) -> Option<u64> {
    match value? {
        Value::Number(number) => number
            .as_u64()
            .or_else(|| number.as_f64().filter(|v| *v >= 0.0).map(|v| v as u64)),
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

fn provider_key(provider_id: &str) -> &str {
    match provider_id {
        "azure-openai" => "azure",
        "google-gemini" => "google",
        other => other,
    }
}

/// Full model list for one provider from models.dev.
pub async fn provider_models(provider_id: &str) -> Result<Vec<ModelInfo>, String> {
    let data = catalog().await?;
    let provider = data
        .get(provider_key(provider_id))
        .ok_or_else(|| format!("models.dev 没有厂商 `{provider_id}`"))?;
    let Some(models) = provider.get("models").and_then(Value::as_object) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(models.len());
    for (id, model) in models {
        let cost = model.get("cost");
        let limit = model.get("limit");
        out.push(ModelInfo {
            id: id.clone(),
            name: model
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string),
            context: as_u64(limit.and_then(|limit| limit.get("context"))),
            output: as_u64(limit.and_then(|limit| limit.get("output"))),
            cost_input: as_f64(cost.and_then(|cost| cost.get("input"))),
            cost_output: as_f64(cost.and_then(|cost| cost.get("output"))),
            cost_cache_read: as_f64(cost.and_then(|cost| cost.get("cache_read"))),
            tools: model.get("tool_call").and_then(Value::as_bool),
            reasoning: model.get("reasoning").and_then(Value::as_bool),
            family: model
                .get("family")
                .and_then(Value::as_str)
                .map(str::to_string),
            release_date: model
                .get("release_date")
                .and_then(Value::as_str)
                .and_then(crate::probe::parse_date),
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// Merge the full models.dev list into one provider config.
///
/// Missing models are added with their metadata and default visibility: free
/// models enabled, paid models disabled. Returns the number of new models.
pub async fn sync_provider(
    config_path: &std::path::Path,
    provider_id: &str,
) -> Result<usize, String> {
    let models = provider_models(provider_id).await?;
    if models.is_empty() {
        return Ok(0);
    }
    // Only enrich models that already exist in the config. Never add catalog
    // entries that the user's provider does not actually expose.
    let existing = match crate::provider::metadata_model_ids(config_path, provider_id) {
        Ok(ids) => ids,
        // A provider without a `models` block cannot be matched against the
        // built-in catalog; the normal sync flow will create the block.
        Err(_) => return Ok(0),
    };
    let existing: std::collections::HashSet<String> = existing.into_iter().collect();
    let models: Vec<ModelInfo> = models
        .into_iter()
        .filter(|model| existing.contains(&model.id))
        .collect();
    if models.is_empty() {
        return Ok(0);
    }
    let added = crate::provider::apply_models(config_path, provider_id, &models)?;
    let _ = crate::catalog::merge_models(provider_id, &models);
    Ok(added)
}

/// Hide every model OpenCode's built-in catalog shows but that the config does
/// not mention. OpenCode can only disable models it knows about, so a model
/// absent from `models` stays visible even when Relay never selected it.
///
/// Entries are added with `disabled: true` and metadata, not as hidden stubs:
/// Relay still shows them under "show disabled" so the user can enable them.
pub async fn hide_builtin_unselected(
    config_path: &std::path::Path,
    provider_id: &str,
) -> Result<usize, String> {
    let visible = tokio::task::spawn_blocking(crate::create::list_opencode_models)
        .await
        .map_err(|err| err.to_string())?;
    hide_with_visible(config_path, provider_id, &visible).await
}

/// Run the unselected-model cleanup for every provider in a config. The
/// `opencode models` command is executed once, then divided by provider.
pub async fn hide_all_unselected(config_path: &std::path::Path) -> Result<usize, String> {
    let visible = tokio::task::spawn_blocking(crate::create::list_opencode_models)
        .await
        .map_err(|err| err.to_string())?;
    let providers = crate::provider::provider_ids(config_path)?;
    let mut total = 0usize;
    for provider in providers {
        total += hide_with_visible(config_path, &provider, &visible).await?;
    }
    Ok(total)
}

async fn hide_with_visible(
    config_path: &std::path::Path,
    provider_id: &str,
    visible: &[String],
) -> Result<usize, String> {
    let visible: Vec<String> = visible
        .iter()
        .filter_map(|reference| {
            let (prefix, model) = reference.split_once('/')?;
            (prefix == provider_id).then(|| model.to_string())
        })
        .collect();
    if visible.is_empty() {
        return Ok(0);
    }
    let existing = match crate::provider::metadata_model_ids(config_path, provider_id) {
        Ok(ids) => ids,
        // A provider without a `models` block cannot be matched against the
        // built-in catalog; the normal sync flow will create the block.
        Err(_) => return Ok(0),
    };
    let existing: std::collections::HashSet<String> = existing.into_iter().collect();
    let extras: Vec<String> = visible
        .into_iter()
        .filter(|id| !existing.contains(id))
        .collect();
    if extras.is_empty() {
        return Ok(0);
    }

    // If an upstream alias already has a canonical entry (e.g. Sensenova
    // `deepseek-flash` → `deepseek-v4.1-flash`), hide the upstream duplicate
    // from Relay instead of showing two rows. It still gets a disabled entry so
    // OpenCode's stale built-in catalog cannot show it.
    let mut alias_extras: Vec<String> = Vec::new();
    let mut normal_extras: Vec<String> = Vec::new();
    for id in extras {
        if let Some(canonical) = crate::provider::canonical_model_id(provider_id, &id) {
            if existing.contains(canonical) {
                alias_extras.push(id);
                continue;
            }
        }
        normal_extras.push(id);
    }

    // Enrich the stubs when models.dev knows the model; otherwise a minimal
    // `{ disabled: true, name }` entry is still enough to hide it in OpenCode.
    let catalog = provider_models(provider_id).await.unwrap_or_default();
    let by_id: std::collections::HashMap<String, ModelInfo> = catalog
        .into_iter()
        .map(|model| (model.id.clone(), model))
        .collect();
    let models: Vec<ModelInfo> = normal_extras
        .into_iter()
        .map(|id| {
            by_id.get(&id).cloned().unwrap_or(ModelInfo {
                id: id.clone(),
                name: Some(id),
                ..Default::default()
            })
        })
        .collect();
    let added = crate::provider::add_disabled_models(config_path, provider_id, &models)?;
    let hidden = crate::provider::add_disabled_stubs(config_path, provider_id, &alias_extras)?;
    Ok(added + hidden)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_model_entries() {
        let data = json!({
            "opencode": {
                "models": {
                    "paid": {
                        "name": "Paid",
                        "limit": { "context": 1000, "output": 100 },
                        "cost": { "input": 1.5, "output": 2.5, "cache_read": 0.1 }
                    },
                    "free": {
                        "name": "Free",
                        "cost": { "input": 0, "output": 0 }
                    }
                }
            }
        });
        let provider = data.get("opencode").unwrap();
        let models = provider.get("models").unwrap().as_object().unwrap();
        assert_eq!(models.len(), 2);
        let paid = &models["paid"];
        assert_eq!(
            as_f64(paid.get("cost").and_then(|c| c.get("input"))),
            Some(1.5)
        );
        assert_eq!(
            as_u64(paid.get("limit").and_then(|l| l.get("context"))),
            Some(1000)
        );
    }
}
