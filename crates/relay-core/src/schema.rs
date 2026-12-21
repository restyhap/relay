use jsonc_parser::parse_to_serde_value;
use serde::Serialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SCHEMA_URL: &str = "https://opencode.ai/config.json";
const MODELS_SCHEMA_URL: &str = "https://models.dev/model-schema.json";
const EXTERNAL_REF: &str = "https://models.dev/model-schema.json#/$defs/Model";
const MAX_AGE_SECS: u64 = 7 * 24 * 60 * 60;
const MAX_SCHEMA_BYTES: usize = 8 * 1024 * 1024;
const MAX_ERRORS: usize = 50;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaIssue {
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaReport {
    pub ok: bool,
    /// network | cache | none
    pub source: String,
    pub fetched_at: Option<u64>,
    pub error_count: usize,
    pub errors: Vec<SchemaIssue>,
    pub note: Option<String>,
}

impl SchemaReport {
    fn failed(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            source: "none".into(),
            fetched_at: None,
            error_count: 1,
            errors: vec![SchemaIssue {
                path: String::new(),
                message: message.into(),
            }],
            note: None,
        }
    }
}

pub async fn validate_config(config_path: &Path) -> SchemaReport {
    let text = match std::fs::read_to_string(config_path) {
        Ok(text) => text,
        Err(err) => return SchemaReport::failed(format!("读取配置失败：{err}")),
    };
    let instance: Value = match parse_to_serde_value(&text, &Default::default()) {
        Ok(value) => value,
        Err(err) => return SchemaReport::failed(format!("JSONC 解析失败：{err}")),
    };

    let (mut schema, models_schema, source, fetched_at, note) = load_schemas().await;
    let Some(mut schema) = schema.take() else {
        return SchemaReport::failed("无法获取 OpenCode schema（网络不可用且没有缓存）。");
    };

    let patched = patch_schema(&mut schema, models_schema.as_ref());
    let validator = match jsonschema::validator_for(&schema) {
        Ok(validator) => validator,
        Err(err) => return SchemaReport::failed(format!("schema 本身无效：{err}")),
    };

    let mut errors = Vec::new();
    for error in validator.iter_errors(&instance).take(MAX_ERRORS) {
        errors.push(SchemaIssue {
            path: error.instance_path().to_string(),
            message: error.to_string(),
        });
    }

    let mut note = note;
    if !patched {
        note = Some(match note {
            Some(existing) => format!("{existing} 模型定义未内联，已跳过该部分校验。"),
            None => "模型定义未内联，已跳过该部分校验。".to_string(),
        });
    }

    SchemaReport {
        ok: errors.is_empty(),
        source,
        fetched_at,
        error_count: errors.len(),
        errors,
        note,
    }
}

type LoadedSchemas = (
    Option<Value>,
    Option<Value>,
    String,
    Option<u64>,
    Option<String>,
);

async fn load_schemas() -> LoadedSchemas {
    let cached = read_cache();
    let age = cached
        .as_ref()
        .map(|(_, _, at)| now_secs().saturating_sub(*at));

    if let Some((schema, models, at)) = cached.as_ref() {
        if age.unwrap_or(u64::MAX) < MAX_AGE_SECS {
            return (
                Some(schema.clone()),
                models.clone(),
                "cache".into(),
                Some(*at),
                None,
            );
        }
    }

    let client = match reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .user_agent(concat!("relay/", env!("CARGO_PKG_VERSION")))
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            if let Some((schema, models, at)) = cached {
                return (
                    Some(schema),
                    models,
                    "cache".into(),
                    Some(at),
                    Some(format!("创建 HTTP 客户端失败，使用缓存：{err}")),
                );
            }
            return (
                None,
                None,
                "none".into(),
                None,
                Some(format!("创建 HTTP 客户端失败：{err}")),
            );
        }
    };

    let schema = fetch_json(&client, SCHEMA_URL).await;
    let models = fetch_json(&client, MODELS_SCHEMA_URL).await;

    match (schema, models) {
        (Ok(schema), models_result) => {
            let models = models_result.ok();
            let at = now_secs();
            let _ = write_cache(&schema, models.as_ref(), at);
            let note = if models.is_none() {
                Some("模型定义拉取失败，已跳过该部分校验。".to_string())
            } else {
                None
            };
            (Some(schema), models, "network".into(), Some(at), note)
        }
        (Err(err), _) => {
            if let Some((schema, models, at)) = cached {
                (
                    Some(schema),
                    models,
                    "cache".into(),
                    Some(at),
                    Some(format!("拉取失败，使用缓存：{err}")),
                )
            } else {
                (None, None, "none".into(), None, Some(err))
            }
        }
    }
}

async fn fetch_json(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|err| format!("请求 {url} 失败：{err}"))?;
    if !response.status().is_success() {
        return Err(format!("{url} 返回 HTTP {}", response.status()));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|err| format!("读取 {url} 失败：{err}"))?;
    if bytes.len() > MAX_SCHEMA_BYTES {
        return Err(format!("{url} 超过 {} MB", MAX_SCHEMA_BYTES / 1024 / 1024));
    }
    serde_json::from_slice(&bytes).map_err(|err| format!("解析 {url} 失败：{err}"))
}

/// Inline models.dev's `Model` definition and rewrite the external `$ref`.
///
/// This keeps validation fully offline: `jsonschema` would otherwise try to
/// resolve the remote reference (and may panic inside an async runtime).
fn patch_schema(schema: &mut Value, models_schema: Option<&Value>) -> bool {
    let model_def = models_schema
        .and_then(|value| value.pointer("/$defs/Model"))
        .cloned();

    let Some(defs) = schema.get_mut("$defs").and_then(Value::as_object_mut) else {
        return false;
    };

    match model_def {
        Some(model) => {
            defs.insert("ModelsDevModel".to_string(), model);
            replace_ref(schema, EXTERNAL_REF, "#/$defs/ModelsDevModel");
            true
        }
        None => {
            defs.insert("ModelsDevModel".to_string(), json!({}));
            replace_ref(schema, EXTERNAL_REF, "#/$defs/ModelsDevModel");
            false
        }
    }
}

fn replace_ref(value: &mut Value, from: &str, to: &str) {
    match value {
        Value::Object(map) => {
            if map.get("$ref").and_then(Value::as_str) == Some(from) {
                map.insert("$ref".to_string(), Value::String(to.to_string()));
            }
            for child in map.values_mut() {
                replace_ref(child, from, to);
            }
        }
        Value::Array(items) => {
            for child in items {
                replace_ref(child, from, to);
            }
        }
        _ => {}
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("relay")
        .join("schema")
}

fn read_cache() -> Option<(Value, Option<Value>, u64)> {
    let dir = cache_dir();
    let schema = read_json(&dir.join("opencode.json"))?;
    let models = read_json(&dir.join("models.json"));
    let meta = read_json(&dir.join("meta.json"));
    let at = meta
        .and_then(|value| value.get("fetchedAt").and_then(Value::as_u64))
        .unwrap_or(0);
    Some((schema, models, at))
}

fn read_json(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_cache(schema: &Value, models: Option<&Value>, at: u64) -> Result<(), String> {
    let dir = cache_dir();
    std::fs::create_dir_all(&dir).map_err(|err| format!("创建缓存目录失败：{err}"))?;
    write_json(&dir.join("opencode.json"), schema)?;
    if let Some(models) = models {
        write_json(&dir.join("models.json"), models)?;
    }
    write_json(&dir.join("meta.json"), &json!({ "fetchedAt": at }))?;
    Ok(())
}

fn write_json(path: &Path, value: &Value) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    let bytes = serde_json::to_vec(value).map_err(|err| format!("序列化缓存失败：{err}"))?;
    std::fs::write(&tmp, bytes).map_err(|err| format!("写入缓存失败：{err}"))?;
    std::fs::rename(&tmp, path).map_err(|err| format!("替换缓存失败：{err}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_ref_is_rewritten() {
        let mut schema = json!({
            "$defs": { "Config": { "$ref": EXTERNAL_REF } }
        });
        let models = json!({
            "$defs": { "Model": { "type": "object", "properties": { "name": { "type": "string" } } } }
        });
        assert!(patch_schema(&mut schema, Some(&models)));
        assert_eq!(
            schema.pointer("/$defs/Config/$ref").and_then(Value::as_str),
            Some("#/$defs/ModelsDevModel")
        );
        assert!(schema.pointer("/$defs/ModelsDevModel").is_some());
    }

    #[test]
    fn missing_models_definition_still_rewrites() {
        let mut schema = json!({ "$defs": { "X": { "$ref": EXTERNAL_REF } } });
        assert!(!patch_schema(&mut schema, None));
        assert_eq!(
            schema.pointer("/$defs/X/$ref").and_then(Value::as_str),
            Some("#/$defs/ModelsDevModel")
        );
    }
}
