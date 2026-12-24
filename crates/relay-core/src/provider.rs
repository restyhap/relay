use crate::store::sha256_hex;
use crate::types::{ModelInfo, ModelRelayRetest};
use crate::writeback::{create_snapshot, find_top_value_span, write_atomic_preserve};
use jsonc_parser::ast::Value as AstValue;
use jsonc_parser::parse_to_serde_value;
use jsonc_parser::{parse_to_ast, CollectOptions, ParseOptions};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDraft {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub package: String,
    /// Path to a 0600 key file referenced by the generated `{file:...}` value.
    pub key_file: Option<String>,
    pub auth_style: String,
    pub model: Option<String>,
    pub model_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveProviderResult {
    pub path: String,
    pub provider_id: String,
    pub removed: bool,
    pub hash: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddProviderResult {
    pub path: String,
    pub provider_id: String,
    pub flavor: String,
    pub hash: String,
}

fn to_v1_package(package: &str) -> String {
    let value = package.to_ascii_lowercase();
    if value.contains("anthropic") {
        "@ai-sdk/anthropic".into()
    } else if value.contains("google") || value.contains("gemini") {
        "@ai-sdk/google".into()
    } else if value.starts_with("@ai-sdk/") {
        package.to_string()
    } else {
        "@ai-sdk/openai-compatible".into()
    }
}

fn to_v2_package(package: &str) -> String {
    let value = package.to_ascii_lowercase();
    if value.contains("anthropic") {
        "@opencode/ai/providers/anthropic".into()
    } else if value.contains("google") || value.contains("gemini") {
        "@opencode/ai/providers/google".into()
    } else if value.starts_with("@opencode/") {
        package.to_string()
    } else {
        "@opencode/ai/providers/openai-compatible".into()
    }
}

fn provider_value(draft: &ProviderDraft, v1: bool) -> Value {
    let model = draft.model.clone().filter(|model| !model.trim().is_empty());
    let model_name = draft
        .model_name
        .clone()
        .filter(|name| !name.trim().is_empty());
    let models = match &model {
        Some(model) => json!({
            model: {
                "name": model_name.unwrap_or_else(|| model.clone()),
            }
        }),
        None => json!({}),
    };

    let mut root = Map::new();
    root.insert(
        "name".into(),
        Value::String(if draft.name.trim().is_empty() {
            draft.id.clone()
        } else {
            draft.name.clone()
        }),
    );

    if v1 {
        root.insert("npm".into(), Value::String(to_v1_package(&draft.package)));
        let mut options = Map::new();
        if !draft.base_url.trim().is_empty() {
            options.insert(
                "baseURL".into(),
                Value::String(draft.base_url.trim().to_string()),
            );
        }
        if let Some(key_file) = draft
            .key_file
            .as_deref()
            .filter(|path| !path.trim().is_empty())
        {
            options.insert(
                "apiKey".into(),
                Value::String(format!("{{file:{}}}", key_file.trim())),
            );
        }
        root.insert("options".into(), Value::Object(options));
    } else {
        root.insert(
            "package".into(),
            Value::String(to_v2_package(&draft.package)),
        );
        let mut settings = Map::new();
        if !draft.base_url.trim().is_empty() {
            settings.insert(
                "baseURL".into(),
                Value::String(draft.base_url.trim().to_string()),
            );
        }
        if let Some(key_file) = draft
            .key_file
            .as_deref()
            .filter(|path| !path.trim().is_empty())
        {
            settings.insert(
                "apiKey".into(),
                Value::String(format!("{{file:{}}}", key_file.trim())),
            );
        }
        root.insert("settings".into(), Value::Object(settings));
    }
    root.insert("models".into(), models);
    Value::Object(root)
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into())
}

/// One model per line. `disabled` is always emitted first so a model can be
/// toggled by editing a single line.
fn format_model_entry(value: &Value) -> String {
    let Some(object) = value.as_object() else {
        return serde_json::to_string(value).unwrap_or_else(|_| "null".into());
    };
    let mut keys: Vec<&String> = object.keys().collect();
    keys.sort_by_key(|key| match key.as_str() {
        "disabled" => 0,
        "name" => 1,
        "limit" => 2,
        "cost" => 3,
        _ => 4,
    });
    let mut out = String::from("{ ");
    for (index, key) in keys.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        out.push_str(&json_string(key));
        out.push_str(": ");
        out.push_str(&serde_json::to_string(&object[*key]).unwrap_or_else(|_| "null".into()));
    }
    out.push_str(" }");
    out
}

/// Format a `models` object. Each model entry is kept on one line.
fn format_models_json(models: &Map<String, Value>, indent: &str) -> String {
    if models.is_empty() {
        return "{}".into();
    }
    let mut out = String::from("{\n");
    for (index, (id, value)) in models.iter().enumerate() {
        if index > 0 {
            out.push_str(",\n");
        }
        out.push_str(indent);
        out.push_str("  ");
        out.push_str(&json_string(id));
        out.push_str(": ");
        out.push_str(&format_model_entry(value));
    }
    out.push('\n');
    out.push_str(indent);
    out.push('}');
    out
}

fn format_provider_block(value: &Value, indent: &str) -> String {
    let Some(object) = value.as_object() else {
        return serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".into());
    };
    let mut out = String::from("{\n");
    for (index, (key, value)) in object.iter().enumerate() {
        if index > 0 {
            out.push_str(",\n");
        }
        out.push_str(indent);
        out.push_str("  ");
        out.push_str(&json_string(key));
        out.push_str(": ");
        if key == "models" {
            if let Some(models) = value.as_object() {
                out.push_str(&format_models_json(models, &format!("{indent}  ")));
            } else {
                out.push_str(&serde_json::to_string(value).unwrap_or_else(|_| "{}".into()));
            }
        } else {
            let pretty = serde_json::to_string_pretty(value).unwrap_or_else(|_| "null".into());
            out.push_str(&pretty.replace('\n', &format!("\n{indent}  ")));
        }
    }
    out.push('\n');
    out.push_str(indent);
    out.push('}');
    out
}

/// Add a provider block to an existing config, using the config's dialect
/// (`providers` for V2, `provider` for V1).
pub fn add_provider(
    path: &Path,
    draft: &ProviderDraft,
    _flavor: &str,
) -> Result<AddProviderResult, String> {
    let text = std::fs::read_to_string(path).map_err(|err| format!("读取配置失败：{err}"))?;
    let (updated, flavor) = insert_provider(&text, draft)?;
    let _ = create_snapshot(path, "add-provider", None);
    write_atomic_preserve(path, updated.as_bytes())?;
    Ok(AddProviderResult {
        path: path.to_string_lossy().to_string(),
        provider_id: draft.id.trim().to_string(),
        flavor,
        hash: sha256_hex(updated.as_bytes()),
    })
}

/// Update an existing provider **in place**: name, package/npm, and
/// settings.baseURL / apiKey, while keeping its models and any other custom
/// fields. This is what "save" must use when the provider already exists;
/// `add_provider` refuses to overwrite and previously left stale base URLs.
pub fn update_provider(path: &Path, draft: &ProviderDraft) -> Result<AddProviderResult, String> {
    let text = std::fs::read_to_string(path).map_err(|err| format!("读取配置失败：{err}"))?;
    let (updated, flavor) = update_provider_text(&text, draft)?;
    let _ = create_snapshot(path, "update-provider", None);
    write_atomic_preserve(path, updated.as_bytes())?;
    Ok(AddProviderResult {
        path: path.to_string_lossy().to_string(),
        provider_id: draft.id.trim().to_string(),
        flavor,
        hash: sha256_hex(updated.as_bytes()),
    })
}

fn update_provider_text(text: &str, draft: &ProviderDraft) -> Result<(String, String), String> {
    let id = draft.id.trim();
    if id.is_empty() {
        return Err("厂商 ID 不能为空".into());
    }
    let parsed = parse_to_ast(text, &CollectOptions::default(), &ParseOptions::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let Some(AstValue::Object(root)) = parsed.value else {
        return Err("配置根节点不是对象".into());
    };
    let (container_key, v1) = if root
        .properties
        .iter()
        .any(|prop| prop.name.as_str() == "providers")
    {
        ("providers", false)
    } else if root
        .properties
        .iter()
        .any(|prop| prop.name.as_str() == "provider")
    {
        ("provider", true)
    } else {
        return Err("配置中没有 providers / provider 块".into());
    };
    let container = root
        .properties
        .iter()
        .find(|prop| prop.name.as_str() == container_key)
        .ok_or("找不到 providers / provider 对象")?;
    let AstValue::Object(providers) = &container.value else {
        return Err("providers / provider 不是对象".into());
    };
    let provider_prop = providers
        .properties
        .iter()
        .find(|prop| prop.name.as_str() == id)
        .ok_or_else(|| format!("配置中没有厂商 `{id}`"))?;
    let AstValue::Object(provider_ast) = &provider_prop.value else {
        return Err("厂商不是对象".into());
    };
    let value_range = provider_ast.range;

    let root_value: Value = parse_to_serde_value(text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let mut provider = root_value
        .get(container_key)
        .and_then(|providers| providers.get(id))
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| format!("配置中没有厂商 `{id}`"))?;

    let name = if draft.name.trim().is_empty() {
        id.to_string()
    } else {
        draft.name.trim().to_string()
    };
    provider.insert("name".into(), Value::String(name));

    let pkg_key = if provider.contains_key("package") {
        "package"
    } else if provider.contains_key("npm") || v1 {
        "npm"
    } else {
        "package"
    };
    if !draft.package.trim().is_empty() {
        let pkg = if pkg_key == "npm" {
            to_v1_package(draft.package.trim())
        } else {
            to_v2_package(draft.package.trim())
        };
        provider.insert(pkg_key.into(), Value::String(pkg));
    }

    let settings_key = if provider.contains_key("settings") {
        "settings"
    } else if provider.contains_key("options") || v1 {
        "options"
    } else {
        "settings"
    };
    let mut settings = provider
        .get(settings_key)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if !draft.base_url.trim().is_empty() {
        let base_key = if settings.contains_key("baseURL") {
            "baseURL"
        } else if settings.contains_key("baseUrl") {
            "baseUrl"
        } else {
            "baseURL"
        };
        settings.insert(
            base_key.into(),
            Value::String(draft.base_url.trim().to_string()),
        );
    }
    if let Some(key_file) = draft
        .key_file
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        // Only rewrite file references; env/plain refs are managed by the user.
        match settings.get("apiKey").and_then(Value::as_str) {
            Some(existing) if existing.starts_with("{file:") => {
                settings.insert(
                    "apiKey".into(),
                    Value::String(format!("{{file:{key_file}}}")),
                );
            }
            None => {
                settings.insert(
                    "apiKey".into(),
                    Value::String(format!("{{file:{key_file}}}")),
                );
            }
            _ => {}
        }
    }
    provider.insert(settings_key.into(), Value::Object(settings));

    let indent = line_indent(text, provider_prop.range.start);
    let block = format_provider_block(&Value::Object(provider), &indent);
    let mut updated = String::with_capacity(text.len() + block.len());
    updated.push_str(&text[..value_range.start]);
    updated.push_str(&block);
    updated.push_str(&text[value_range.end..]);
    parse_to_serde_value::<Value>(&updated, &Default::default())
        .map_err(|err| format!("写入后解析失败：{err}"))?;
    Ok((updated, if v1 { "v1".into() } else { "v2".into() }))
}

fn insert_provider(text: &str, draft: &ProviderDraft) -> Result<(String, String), String> {
    let id = draft.id.trim();
    if id.is_empty() {
        return Err("厂商 ID 不能为空".into());
    }
    let value: Value = parse_to_serde_value(text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let object = value.as_object().ok_or("配置根节点不是对象")?;

    let (key, v1) = if object.contains_key("providers") {
        ("providers", false)
    } else if object.contains_key("provider") {
        ("provider", true)
    } else {
        return Err("目标配置没有 providers/provider 块；请先补全".into());
    };
    if object
        .get(key)
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(id))
        .is_some()
    {
        return Err(format!("厂商 `{id}` 已存在"));
    }

    let provider = provider_value(draft, v1);
    let pretty = format_provider_block(&provider, "    ");
    let span = find_top_value_span(text, key).ok_or("找不到 providers/provider 对象")?;
    let inner_start = span.start + 1;
    let inner_end = span.end.saturating_sub(1);
    let inside = &text[inner_start..inner_end];
    let trimmed_inside = inside.trim_end();
    let empty = trimmed_inside.trim().is_empty();
    let insert_at = inner_start + trimmed_inside.len();
    let prefix = if empty || trimmed_inside.ends_with(',') {
        "\n    "
    } else {
        ",\n    "
    };
    let encoded_id = serde_json::to_string(id).map_err(|err| format!("编码失败：{err}"))?;

    let mut updated = String::with_capacity(text.len() + pretty.len() + 32);
    updated.push_str(&text[..insert_at]);
    updated.push_str(prefix);
    updated.push_str(&encoded_id);
    updated.push_str(": ");
    updated.push_str(&pretty);
    updated.push_str(&text[insert_at..]);

    parse_to_serde_value::<Value>(&updated, &Default::default())
        .map_err(|err| format!("写入后解析失败：{err}"))?;
    Ok((updated, if v1 { "v1".into() } else { "v2".into() }))
}

fn line_indent(text: &str, pos: usize) -> String {
    let start = text[..pos].rfind('\n').map(|index| index + 1).unwrap_or(0);
    text[start..pos]
        .chars()
        .take_while(|ch| *ch == ' ' || *ch == '\t')
        .collect()
}

fn model_free_status(value: &Value) -> Option<bool> {
    let cost = value.get("cost");
    let input = cost
        .and_then(|cost| cost.get("input"))
        .and_then(Value::as_f64);
    let output = cost
        .and_then(|cost| cost.get("output"))
        .and_then(Value::as_f64);
    match (input, output) {
        (Some(input), Some(output)) => Some(input == 0.0 && output == 0.0),
        _ => None,
    }
}

fn merge_model_metadata(entry: &mut Value, info: &ModelInfo, v1: bool) -> bool {
    let Some(object) = entry.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    if object.get("name").is_none() {
        let name = info.name.clone().unwrap_or_else(|| info.id.clone());
        object.insert("name".into(), Value::String(name));
        changed = true;
    }
    if info.context.is_some() || info.output.is_some() {
        if !object.get("limit").map(Value::is_object).unwrap_or(false) {
            object.insert("limit".into(), Value::Object(Map::new()));
            changed = true;
        }
        if let Some(limit) = object.get_mut("limit").and_then(Value::as_object_mut) {
            if let Some(context) = info.context {
                if !limit.contains_key("context") {
                    limit.insert("context".into(), Value::Number(context.into()));
                    changed = true;
                }
            }
            if let Some(output) = info.output {
                if !limit.contains_key("output") {
                    limit.insert("output".into(), Value::Number(output.into()));
                    changed = true;
                }
            }
        }
    }
    if info.cost_input.is_some() || info.cost_output.is_some() {
        if !object.get("cost").map(Value::is_object).unwrap_or(false) {
            object.insert("cost".into(), Value::Object(Map::new()));
            changed = true;
        }
        if let Some(cost) = object.get_mut("cost").and_then(Value::as_object_mut) {
            if let Some(input) = info.cost_input {
                if !cost.contains_key("input") {
                    if let Some(number) = serde_json::Number::from_f64(input) {
                        cost.insert("input".into(), Value::Number(number));
                        changed = true;
                    }
                }
            }
            if let Some(output) = info.cost_output {
                if !cost.contains_key("output") {
                    if let Some(number) = serde_json::Number::from_f64(output) {
                        cost.insert("output".into(), Value::Number(number));
                        changed = true;
                    }
                }
            }
            if let Some(cache_read) = info.cost_cache_read {
                if v1 {
                    if !cost.contains_key("cache_read") {
                        if let Some(number) = serde_json::Number::from_f64(cache_read) {
                            cost.insert("cache_read".into(), Value::Number(number));
                            changed = true;
                        }
                    }
                } else {
                    if !cost.get("cache").map(Value::is_object).unwrap_or(false) {
                        cost.insert("cache".into(), Value::Object(Map::new()));
                        changed = true;
                    }
                    if let Some(cache) = cost.get_mut("cache").and_then(Value::as_object_mut) {
                        if !cache.contains_key("read") {
                            if let Some(number) = serde_json::Number::from_f64(cache_read) {
                                cache.insert("read".into(), Value::Number(number));
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
    }
    changed
}

/// Replace a provider's `models` object, preserving the surrounding JSONC text.
fn replace_models_map(
    text: &str,
    provider_id: &str,
    models: &Map<String, Value>,
) -> Result<String, String> {
    let parsed = parse_to_ast(text, &CollectOptions::default(), &ParseOptions::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let Some(AstValue::Object(root)) = parsed.value else {
        return Err("配置根节点不是对象".into());
    };
    let container = root
        .properties
        .iter()
        .find(|prop| prop.name.as_str() == "providers" || prop.name.as_str() == "provider")
        .ok_or("配置中没有 providers / provider 块")?;
    let AstValue::Object(providers) = &container.value else {
        return Err("providers / provider 不是对象".into());
    };
    let Some(provider_prop) = providers
        .properties
        .iter()
        .find(|prop| prop.name.as_str() == provider_id)
    else {
        return Err(format!("配置中没有厂商 `{provider_id}`"));
    };
    let AstValue::Object(provider_ast) = &provider_prop.value else {
        return Err("厂商不是对象".into());
    };
    let models_prop = provider_ast
        .properties
        .iter()
        .find(|prop| prop.name.as_str() == "models");
    let models_range = match models_prop {
        Some(prop) => match &prop.value {
            AstValue::Object(object) => Some(object.range),
            _ => return Err("厂商的 models 不是对象".into()),
        },
        None => None,
    };

    if let Some(range) = models_range {
        let indent = line_indent(text, range.start);
        let replacement = format_models_json(models, &indent);
        let mut updated = String::with_capacity(text.len() + replacement.len());
        updated.push_str(&text[..range.start]);
        updated.push_str(&replacement);
        updated.push_str(&text[range.end..]);
        Ok(updated)
    } else {
        let provider_indent = line_indent(text, provider_prop.range.start);
        let indent = format!("{provider_indent}  ");
        let leading = if provider_ast.properties.is_empty() {
            ""
        } else {
            ","
        };
        let block = format!(
            "{leading}\n{indent}\"models\": {}",
            format_models_json(models, &indent)
        );
        let insert_at = text[..provider_ast.range.end - 1].trim_end().len();
        let mut updated = String::with_capacity(text.len() + block.len());
        updated.push_str(&text[..insert_at]);
        updated.push_str(&block);
        updated.push_str(&text[insert_at..]);
        Ok(updated)
    }
}

/// Merge tested model metadata into one provider's `models` map.
///
/// Existing entries are preserved; missing ids are added with name/limit/cost.
/// Newly added paid models are disabled by default, free ones stay enabled.
/// Free models are placed first, then the rest by id.
/// Some upstream catalogs expose aliases whose ID differs from the model name
/// users expect. Keep the upstream ID in `modelID` while exposing a canonical
/// key to OpenCode and Relay.
pub fn canonical_model_id(provider_id: &str, upstream_id: &str) -> Option<&'static str> {
    match (provider_id, upstream_id) {
        // Sensenova's `deepseek-flash` is DeepSeek V4.1 Flash; the upstream
        // endpoint still expects `deepseek-flash`.
        ("sensenova", "deepseek-flash") => Some("deepseek-v4.1-flash"),
        _ => None,
    }
}

pub fn canonical_model_name(provider_id: &str, id: &str) -> Option<&'static str> {
    match (provider_id, id) {
        ("sensenova", "deepseek-v4.1-flash") => Some("DeepSeek V4.1 Flash"),
        _ => None,
    }
}

/// Rewrite a probe result for display/catalog use.
pub fn canonicalize_model_infos(provider_id: &str, infos: &mut [ModelInfo]) {
    for info in infos {
        if let Some(canonical) = canonical_model_id(provider_id, &info.id) {
            info.id = canonical.to_string();
            if let Some(name) = canonical_model_name(provider_id, canonical) {
                info.name = Some(name.to_string());
            }
        }
    }
}

pub fn apply_models(
    config_path: &Path,
    provider_id: &str,
    models: &[ModelInfo],
) -> Result<usize, String> {
    if models.is_empty() {
        return Ok(0);
    }
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root_value: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let existing_models = root_value
        .get("providers")
        .or_else(|| root_value.get("provider"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(provider_id))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    let v1 = root_value.get("provider").is_some() && root_value.get("providers").is_none();
    let mut merged = existing_models;
    let mut added = 0usize;
    let mut changed = false;
    for info in models {
        let canonical = canonical_model_id(provider_id, &info.id);
        let key = canonical.unwrap_or(&info.id).to_string();
        // Moving an alias to its canonical key keeps the old entry's explicit
        // choices (disabled, limits, prices) instead of resetting them.
        let legacy = if canonical.is_some() {
            merged.remove(&info.id)
        } else {
            None
        };
        if legacy.is_some() {
            changed = true;
        }
        let entry = merged.entry(key.clone()).or_insert_with(|| {
            added += 1;
            let mut object = Map::new();
            object.insert(
                "name".into(),
                Value::String(
                    canonical_model_name(provider_id, &key)
                        .map(str::to_string)
                        .or_else(|| info.name.clone())
                        .unwrap_or_else(|| key.clone()),
                ),
            );
            // Newly discovered models must never appear in OpenCode until the
            // user explicitly selects them in Relay.
            object.insert("disabled".into(), Value::Bool(true));
            Value::Object(object)
        });
        if let Some(legacy) = legacy {
            if let (Some(old), Some(new)) = (legacy.as_object(), entry.as_object_mut()) {
                // Visibility is an explicit user choice; always carry it over.
                if let Some(value) = old.get("disabled") {
                    if new.get("disabled") != Some(value) {
                        new.insert("disabled".into(), value.clone());
                        changed = true;
                    }
                }
                for field in ["limit", "cost", "name"] {
                    if !new.contains_key(field) {
                        if let Some(value) = old.get(field) {
                            new.insert(field.into(), value.clone());
                            changed = true;
                        }
                    }
                }
            }
        }
        if canonical.is_some() {
            if let Some(object) = entry.as_object_mut() {
                let field = if v1 { "id" } else { "modelID" };
                if object.get(field).and_then(Value::as_str) != Some(info.id.as_str()) {
                    object.insert(field.into(), Value::String(info.id.clone()));
                    changed = true;
                }
                if let Some(name) = canonical_model_name(provider_id, &key) {
                    let current = object.get("name").and_then(Value::as_str);
                    if current.is_none() || current == Some(info.id.as_str()) {
                        object.insert("name".into(), Value::String(name.into()));
                        changed = true;
                    }
                }
            }
        }
        if merge_model_metadata(entry, info, v1) {
            changed = true;
        }
        let free = model_free_status(entry);
        if let Some(object) = entry.as_object_mut() {
            if !object.contains_key("disabled") {
                if let Some(free) = free {
                    object.insert("disabled".into(), Value::Bool(!free));
                    changed = true;
                }
            }
        }
    }
    if added == 0 && !changed {
        return Ok(0);
    }

    let mut pairs: Vec<(String, Value)> = merged.into_iter().collect();
    let rank = |value: &Value| match model_free_status(value) {
        Some(true) => 0,
        Some(false) => 1,
        None => 2,
    };
    pairs.sort_by(|(left_id, left), (right_id, right)| {
        rank(left)
            .cmp(&rank(right))
            .then_with(|| left_id.to_lowercase().cmp(&right_id.to_lowercase()))
    });
    let ordered: Map<String, Value> = pairs.into_iter().collect();
    let updated = replace_models_map(&text, provider_id, &ordered)?;

    let check: Value = parse_to_serde_value(&updated, &Default::default())
        .map_err(|err| format!("写入后解析失败：{err}"))?;
    let models_after = check
        .get("providers")
        .or_else(|| check.get("provider"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(provider_id))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_object)
        .ok_or("写入后找不到 models 对象")?;
    if models.iter().any(|info| {
        let key = canonical_model_id(provider_id, &info.id).unwrap_or(&info.id);
        !models_after.contains_key(key)
    }) {
        return Err("写入后仍有模型缺失，已中止".into());
    }

    let _ = create_snapshot(config_path, "apply-models", None);
    write_atomic_preserve(config_path, updated.as_bytes())?;
    Ok(added)
}

fn is_plain_disabled_stub(value: &Value) -> bool {
    value
        .as_object()
        .map(|object| {
            object.len() == 1 && object.get("disabled").and_then(Value::as_bool) == Some(true)
        })
        .unwrap_or(false)
}

/// Provider IDs declared in a config.
pub fn provider_ids(config_path: &Path) -> Result<Vec<String>, String> {
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let value: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let providers = value
        .get("providers")
        .or_else(|| value.get("provider"))
        .and_then(Value::as_object)
        .ok_or("配置中没有 providers")?;
    Ok(providers.keys().cloned().collect())
}

/// IDs currently present in one provider's `models` block.
pub fn model_ids(config_path: &Path, provider_id: &str) -> Result<Vec<String>, String> {
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let value: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let models = value
        .get("providers")
        .or_else(|| value.get("provider"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(provider_id))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_object)
        .ok_or_else(|| format!("厂商 `{provider_id}` 没有 models 块"))?;
    Ok(models.keys().cloned().collect())
}

/// IDs that carry real model metadata (excludes pure disabled hide markers).
pub fn metadata_model_ids(config_path: &Path, provider_id: &str) -> Result<Vec<String>, String> {
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let value: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let models = value
        .get("providers")
        .or_else(|| value.get("provider"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(provider_id))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_object)
        .ok_or_else(|| format!("厂商 `{provider_id}` 没有 models 块"))?;
    Ok(models
        .iter()
        .filter(|(_, value)| !is_plain_disabled_stub(value))
        .map(|(id, _)| id.clone())
        .collect())
}

/// Keep only the listed model ids in one provider's `models` block.
pub fn prune_models(
    config_path: &Path,
    provider_id: &str,
    keep: &[String],
) -> Result<usize, String> {
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root_value: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let models = root_value
        .get("providers")
        .or_else(|| root_value.get("provider"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(provider_id))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| format!("厂商 `{provider_id}` 没有 models 块"))?;
    let keep: std::collections::HashSet<&str> = keep.iter().map(String::as_str).collect();
    let mut kept = Map::new();
    for (id, value) in models {
        if keep.contains(id.as_str()) {
            kept.insert(id, value);
        }
    }
    let removed = kept.len().saturating_sub(kept.len());
    let _ = removed;
    let updated = replace_models_map(&text, provider_id, &kept)?;
    parse_to_serde_value::<Value>(&updated, &Default::default())
        .map_err(|err| format!("写入后解析失败：{err}"))?;
    let _ = create_snapshot(config_path, "prune-models", None);
    write_atomic_preserve(config_path, updated.as_bytes())?;
    Ok(removed)
}

fn strip_order_prefix(name: &str) -> String {
    let trimmed = name.trim_start();
    let digits = trimmed.chars().take_while(|ch| ch.is_ascii_digit()).count();
    if digits > 0 {
        let rest = trimmed[digits..].trim_start();
        if rest.starts_with('|')
            || rest.starts_with('.')
            || rest.starts_with(':')
            || rest.starts_with('-')
            || rest.starts_with('·')
        {
            return rest[1..].trim_start().to_string();
        }
    }
    name.trim().to_string()
}

/// OpenCode (v2.4.2) hard-pins `opencode-go` first and `opencode` second in the
/// `/models` picker; name prefixes cannot move either of them. Relay keeps both
/// pinned in its own list too. All other providers take part in normal `NN |`
/// numbering and dragging.
pub const PINNED_PROVIDER_IDS: [&str; 2] = ["opencode-go", "opencode"];

pub fn is_pinned_provider(provider_id: &str) -> bool {
    PINNED_PROVIDER_IDS.contains(&provider_id)
}

/// Apply a display order by prefixing each provider name with `NN | ...`.
/// OpenCode's TUI sorts third-party provider groups by display name, so this
/// changes their order in the `/models` picker; the provider IDs stay
/// untouched. `opencode-go` and `opencode` are the pinned first-party
/// providers: they keep their base names, while every other provider is
/// numbered from `01`.
pub fn reorder_providers(config_path: &Path, ordered_ids: &[String]) -> Result<usize, String> {
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let parsed = parse_to_ast(&text, &CollectOptions::default(), &ParseOptions::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let Some(AstValue::Object(root)) = parsed.value else {
        return Err("配置根节点不是对象".into());
    };
    let container = root
        .properties
        .iter()
        .find(|prop| prop.name.as_str() == "providers" || prop.name.as_str() == "provider")
        .ok_or("配置中没有 providers / provider 块")?;
    let AstValue::Object(providers) = &container.value else {
        return Err("providers / provider 不是对象".into());
    };

    let mut replacements: Vec<(usize, usize, String)> = Vec::new();
    let mut index = 0usize;
    for id in ordered_ids {
        let pinned = is_pinned_provider(id);
        let Some(prop) = providers
            .properties
            .iter()
            .find(|prop| prop.name.as_str() == id)
        else {
            continue;
        };
        let AstValue::Object(provider) = &prop.value else {
            continue;
        };
        let base = provider
            .properties
            .iter()
            .find(|prop| prop.name.as_str() == "name")
            .and_then(|prop| match &prop.value {
                AstValue::StringLit(lit) => Some(lit.value.as_ref()),
                _ => None,
            })
            .map(strip_order_prefix)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| id.clone());
        let next = if pinned {
            // OpenCode pins `opencode-go` and `opencode` at the top of
            // `/models` regardless of `name`; keep the name without a number.
            base
        } else {
            index += 1;
            format!("{:02} | {base}", index)
        };
        let encoded = serde_json::to_string(&next).map_err(|err| format!("编码失败：{err}"))?;
        if let Some(name_prop) = provider
            .properties
            .iter()
            .find(|prop| prop.name.as_str() == "name")
        {
            if let AstValue::StringLit(lit) = &name_prop.value {
                replacements.push((lit.range.start, lit.range.end, encoded));
            }
        } else {
            let insert_at = text[..provider.range.end - 1].trim_end().len();
            let leading = if provider.properties.is_empty() {
                ""
            } else {
                ","
            };
            let indent = line_indent(&text, prop.range.start);
            replacements.push((
                insert_at,
                insert_at,
                format!("{leading}\n{indent}  \"name\": {encoded}"),
            ));
        }
    }
    replacements.sort_by_key(|(start, _, _)| std::cmp::Reverse(*start));
    let mut updated = text.clone();
    for (start, end, replacement) in replacements {
        updated.replace_range(start..end, &replacement);
    }
    parse_to_serde_value::<Value>(&updated, &Default::default())
        .map_err(|err| format!("写入后解析失败：{err}"))?;
    let _ = create_snapshot(config_path, "reorder-providers", None);
    write_atomic_preserve(config_path, updated.as_bytes())?;
    Ok(ordered_ids.len())
}

/// Reorder one provider's `models` object so keys follow `ordered_ids`.
/// OpenCode shows a provider's models in JSON key order, so rewriting the key
/// order changes their sequence in the `/models` picker. Missing ids are kept
/// at the end in their original order. Returns the number of reordered ids.
pub fn reorder_models(
    config_path: &Path,
    provider_id: &str,
    ordered_ids: &[String],
) -> Result<usize, String> {
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root_value: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let models = root_value
        .get("providers")
        .or_else(|| root_value.get("provider"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(provider_id))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| format!("厂商 `{provider_id}` 没有 models 块"))?;
    if models.len() < 2 {
        return Ok(0);
    }

    // Build the new key order: listed ids first (only those that exist), then
    // any ids the caller omitted, in their original order.
    let mut order: Vec<String> = Vec::with_capacity(models.len());
    for id in ordered_ids {
        if models.contains_key(id) && !order.contains(id) {
            order.push(id.clone());
        }
    }
    for id in models.keys() {
        if !order.contains(id) {
            order.push(id.clone());
        }
    }
    let mut reordered = Map::new();
    for id in &order {
        if let Some(value) = models.get(id) {
            reordered.insert(id.clone(), value.clone());
        }
    }
    if reordered.len() < 2 {
        return Ok(0);
    }

    let updated = replace_models_map(&text, provider_id, &reordered)?;
    parse_to_serde_value::<Value>(&updated, &Default::default())
        .map_err(|err| format!("写入后解析失败：{err}"))?;
    let _ = create_snapshot(config_path, "reorder-models", None);
    write_atomic_preserve(config_path, updated.as_bytes())?;
    Ok(order.len())
}

/// Add minimal `{ "disabled": true }` entries for model ids that are not in the
/// config. Used only to hide models from OpenCode's built-in catalog.
pub fn add_disabled_stubs(
    config_path: &Path,
    provider_id: &str,
    ids: &[String],
) -> Result<usize, String> {
    if ids.is_empty() {
        return Ok(0);
    }
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root_value: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let mut models = root_value
        .get("providers")
        .or_else(|| root_value.get("provider"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(provider_id))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| format!("厂商 `{provider_id}` 没有 models 块"))?;
    let mut added = 0usize;
    for id in ids {
        if !models.contains_key(id) {
            let mut stub = Map::new();
            stub.insert("disabled".into(), Value::Bool(true));
            stub.insert("__relay_hidden".into(), Value::Bool(true));
            models.insert(id.clone(), Value::Object(stub));
            added += 1;
        }
    }
    if added == 0 {
        return Ok(0);
    }
    let updated = replace_models_map(&text, provider_id, &models)?;
    parse_to_serde_value::<Value>(&updated, &Default::default())
        .map_err(|err| format!("写入后解析失败：{err}"))?;
    let _ = create_snapshot(config_path, "hide-builtin-models", None);
    write_atomic_preserve(config_path, updated.as_bytes())?;
    Ok(added)
}

/// Add models as `disabled: true` with metadata. Unlike `add_disabled_stubs`,
/// these entries stay visible in Relay's own model table so the user can enable
/// them later; OpenCode hides them because `disabled` is true.
pub fn add_disabled_models(
    config_path: &Path,
    provider_id: &str,
    models: &[ModelInfo],
) -> Result<usize, String> {
    if models.is_empty() {
        return Ok(0);
    }
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root_value: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let mut merged = root_value
        .get("providers")
        .or_else(|| root_value.get("provider"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(provider_id))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| format!("厂商 `{provider_id}` 没有 models 块"))?;
    let v1 = root_value.get("provider").is_some() && root_value.get("providers").is_none();
    let mut added = 0usize;
    for info in models {
        if merged.contains_key(&info.id) {
            continue;
        }
        let mut object = Map::new();
        object.insert(
            "name".into(),
            Value::String(info.name.clone().unwrap_or_else(|| info.id.clone())),
        );
        object.insert("disabled".into(), Value::Bool(true));
        let mut entry = Value::Object(object);
        merge_model_metadata(&mut entry, info, v1);
        merged.insert(info.id.clone(), entry);
        added += 1;
    }
    if added == 0 {
        return Ok(0);
    }
    let updated = replace_models_map(&text, provider_id, &merged)?;
    parse_to_serde_value::<Value>(&updated, &Default::default())
        .map_err(|err| format!("写入后解析失败：{err}"))?;
    let _ = create_snapshot(config_path, "hide-unselected-models", None);
    write_atomic_preserve(config_path, updated.as_bytes())?;
    Ok(added)
}

/// Mark verified-free models with `cost: {input: 0, output: 0}` so the UI's
/// free badge reflects measured reality. Only fills in missing cost data;
/// existing values are kept. Returns the number of entries changed.
pub fn mark_verified_free(
    config_path: &Path,
    provider_id: &str,
    ids: &[String],
) -> Result<usize, String> {
    use std::collections::HashSet;
    if ids.is_empty() {
        return Ok(0);
    }
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root_value: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let mut merged = root_value
        .get("providers")
        .or_else(|| root_value.get("provider"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(provider_id))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| format!("厂商 `{provider_id}` 没有 models 块"))?;
    let wanted: HashSet<String> = ids.iter().cloned().collect();
    let mut changed = 0usize;
    for (id, value) in merged.iter_mut() {
        if !wanted.contains(id) {
            continue;
        }
        let Some(object) = value.as_object_mut() else {
            continue;
        };
        let cost = object
            .entry("cost".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(cost) = cost.as_object_mut() {
            let already = cost.get("input").and_then(Value::as_f64) == Some(0.0)
                && cost.get("output").and_then(Value::as_f64) == Some(0.0);
            if !already {
                cost.insert("input".to_string(), Value::from(0.0));
                cost.insert("output".to_string(), Value::from(0.0));
                changed += 1;
            }
        }
    }
    if changed == 0 {
        return Ok(0);
    }
    let updated = replace_models_map(&text, provider_id, &merged)?;
    parse_to_serde_value::<Value>(&updated, &Default::default())
        .map_err(|err| format!("写入后解析失败：{err}"))?;
    let _ = create_snapshot(config_path, "mark-verified-free", None);
    write_atomic_preserve(config_path, updated.as_bytes())?;
    Ok(changed)
}

/// Enable only the listed models for one provider and disable the rest.
/// Disable one model in the config (see `disable_models`).
pub fn disable_model(config_path: &Path, provider_id: &str, model_id: &str) -> Result<(), String> {
    disable_models(config_path, provider_id, &[model_id.to_string()])?;
    Ok(())
}

/// 启用已存在的模型条目（把 `disabled` 置回 false）。只改一个字段，
/// 不存在时返回错误而不新建条目。
pub fn enable_model(config_path: &Path, provider_id: &str, model_id: &str) -> Result<(), String> {
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root_value: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let mut models = root_value
        .get("providers")
        .or_else(|| root_value.get("provider"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(provider_id))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| format!("厂商 `{provider_id}` 没有 models 块"))?;
    let Some(mut value) = models.get(model_id).cloned() else {
        return Err(format!("配置中不存在模型 `{model_id}`"));
    };
    let Some(object) = value.as_object_mut() else {
        return Err(format!("模型 `{model_id}` 不是对象"));
    };
    if object.get("disabled") == Some(&Value::Bool(false)) {
        return Ok(());
    }
    object.insert("disabled".into(), Value::Bool(false));
    models.insert(model_id.to_string(), value);
    let updated = replace_models_map(&text, provider_id, &models)?;
    parse_to_serde_value::<Value>(&updated, &Default::default())
        .map_err(|err| format!("写入后解析失败：{err}"))?;
    let _ = create_snapshot(config_path, "enable-model", None);
    write_atomic_preserve(config_path, updated.as_bytes())?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct ModelRelayUpdate {
    /// Config `models` map key.
    pub model_id: String,
    pub delisted: Option<bool>,
    pub auto_imported: Option<bool>,
    pub new_model: Option<bool>,
    pub billing: Option<String>,
    pub retest: Option<ModelRelayRetest>,
}

/// Persist Relay model metadata under `models[key].__relay` in the config file.
/// This is the single source for downlisted/test/auto-imported UI state.
pub fn update_model_relay_meta(
    config_path: &Path,
    provider_id: &str,
    updates: &[ModelRelayUpdate],
) -> Result<usize, String> {
    if updates.is_empty() {
        return Ok(0);
    }
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root_value: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let mut models = root_value
        .get("providers")
        .or_else(|| root_value.get("provider"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(provider_id))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| format!("厂商 `{provider_id}` 没有 models 块"))?;
    let mut updated_count = 0usize;
    for update in updates {
        let Some(value) = models.get_mut(&update.model_id) else {
            continue;
        };
        let before = value.clone();
        let Some(object) = value.as_object_mut() else {
            continue;
        };
        let relay_value = object
            .entry("__relay".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !relay_value.is_object() {
            *relay_value = Value::Object(Map::new());
        }
        if let Some(relay) = relay_value.as_object_mut() {
            if let Some(delisted) = update.delisted {
                if delisted {
                    relay.insert("delisted".into(), Value::Bool(true));
                } else {
                    relay.remove("delisted");
                }
            }
            if let Some(auto_imported) = update.auto_imported {
                if auto_imported {
                    relay.insert("autoImported".into(), Value::Bool(true));
                } else {
                    relay.remove("autoImported");
                }
            }
            if let Some(new_model) = update.new_model {
                if new_model {
                    relay.insert("newModel".into(), Value::Bool(true));
                } else {
                    relay.remove("newModel");
                }
            }
            if let Some(billing) = &update.billing {
                relay.insert("billing".into(), Value::String(billing.clone()));
            }
            if let Some(retest) = &update.retest {
                let value = serde_json::to_value(retest)
                    .map_err(|err| format!("序列化测试结果失败：{err}"))?;
                relay.insert("retest".into(), value);
            }
        }
        if object
            .get("__relay")
            .and_then(Value::as_object)
            .is_some_and(Map::is_empty)
        {
            object.remove("__relay");
        }
        if *value != before {
            updated_count += 1;
        }
    }
    if updated_count == 0 {
        return Ok(0);
    }
    let updated = replace_models_map(&text, provider_id, &models)?;
    parse_to_serde_value::<Value>(&updated, &Default::default())
        .map_err(|err| format!("写入后解析失败：{err}"))?;
    let _ = create_snapshot(config_path, "model-relay-meta", None);
    write_atomic_preserve(config_path, updated.as_bytes())?;
    Ok(updated_count)
}

/// Config keys currently carrying the batch-import auto-activation marker.
pub fn auto_imported_model_keys(
    config_path: &Path,
    provider_id: &str,
) -> Result<std::collections::HashSet<String>, String> {
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root_value: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let models = root_value
        .get("providers")
        .or_else(|| root_value.get("provider"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(provider_id))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    Ok(models
        .into_iter()
        .filter(|(_, value)| {
            value
                .get("__relay")
                .and_then(|relay| relay.get("autoImported"))
                .and_then(Value::as_bool)
                == Some(true)
        })
        .map(|(key, _)| key)
        .collect())
}

/// Config keys currently carrying the downlisted marker.
pub fn delisted_model_keys(
    config_path: &Path,
    provider_id: &str,
) -> Result<std::collections::HashSet<String>, String> {
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root_value: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let models = root_value
        .get("providers")
        .or_else(|| root_value.get("provider"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(provider_id))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    Ok(models
        .into_iter()
        .filter(|(_, value)| {
            value
                .get("__relay")
                .and_then(|relay| relay.get("delisted"))
                .and_then(Value::as_bool)
                == Some(true)
        })
        .map(|(key, _)| key)
        .collect())
}

/// 从配置中批量彻底删除模型条目；返回实际删除的条目数。
/// 同厂商其它模型和元数据保持不变，整批只写一次并创建配置快照。
pub fn remove_models(
    config_path: &Path,
    provider_id: &str,
    model_ids: &[String],
) -> Result<usize, String> {
    if model_ids.is_empty() {
        return Ok(0);
    }
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root_value: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let mut models = root_value
        .get("providers")
        .or_else(|| root_value.get("provider"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(provider_id))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| format!("厂商 `{provider_id}` 没有 models 块"))?;
    let mut removed = 0usize;
    for model_id in model_ids {
        if models.remove(model_id).is_some() {
            removed += 1;
        }
    }
    if removed == 0 {
        return Ok(0);
    }
    let updated = replace_models_map(&text, provider_id, &models)?;
    parse_to_serde_value::<Value>(&updated, &Default::default())
        .map_err(|err| format!("写入后解析失败：{err}"))?;
    let _ = create_snapshot(config_path, "remove-model", None);
    write_atomic_preserve(config_path, updated.as_bytes())?;
    Ok(removed)
}

/// 从配置中彻底删除一个模型条目；返回是否确实删除了条目。
pub fn remove_model(
    config_path: &Path,
    provider_id: &str,
    model_id: &str,
) -> Result<bool, String> {
    Ok(remove_models(config_path, provider_id, &[model_id.to_string()])? > 0)
}

/// Disable several models at once (single snapshot + write). Existing entries
/// keep their metadata and only get `disabled: true`; models unknown to the
/// config are added as disabled stubs.
pub fn disable_models(
    config_path: &Path,
    provider_id: &str,
    model_ids: &[String],
) -> Result<usize, String> {
    if model_ids.is_empty() {
        return Ok(0);
    }
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root_value: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let mut models = root_value
        .get("providers")
        .or_else(|| root_value.get("provider"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(provider_id))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    let mut changed = 0usize;
    for model_id in model_ids {
        match models.get(model_id).cloned() {
            Some(mut value) => {
                match value.as_object_mut() {
                    Some(object) => {
                        if object.get("disabled") == Some(&Value::Bool(true)) {
                            continue;
                        }
                        object.insert("disabled".into(), Value::Bool(true));
                    }
                    None => {
                        let mut object = Map::new();
                        object.insert("disabled".into(), Value::Bool(true));
                        value = Value::Object(object);
                    }
                }
                models.insert(model_id.clone(), value);
                changed += 1;
            }
            None => {
                let mut object = Map::new();
                object.insert("name".into(), Value::String(model_id.clone()));
                object.insert("disabled".into(), Value::Bool(true));
                models.insert(model_id.clone(), Value::Object(object));
                changed += 1;
            }
        }
    }
    if changed == 0 {
        return Ok(0);
    }

    let updated = replace_models_map(&text, provider_id, &models)?;
    parse_to_serde_value::<Value>(&updated, &Default::default())
        .map_err(|err| format!("写入后解析失败：{err}"))?;
    let _ = create_snapshot(config_path, "disable-models", None);
    write_atomic_preserve(config_path, updated.as_bytes())?;
    Ok(changed)
}

pub fn set_model_selection(
    config_path: &Path,
    provider_id: &str,
    enabled: &[String],
) -> Result<usize, String> {
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root_value: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let models = root_value
        .get("providers")
        .or_else(|| root_value.get("provider"))
        .and_then(Value::as_object)
        .and_then(|providers| providers.get(provider_id))
        .and_then(|provider| provider.get("models"))
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| format!("厂商 `{provider_id}` 没有 models 块"))?;
    let enabled: std::collections::HashSet<&str> = enabled.iter().map(String::as_str).collect();
    let mut updated_models = Map::new();
    let mut hidden = 0usize;
    for (id, mut value) in models {
        let keep = enabled.contains(id.as_str());
        if !keep {
            hidden += 1;
        }
        if let Some(object) = value.as_object_mut() {
            object.insert("disabled".into(), Value::Bool(!keep));
        }
        updated_models.insert(id, value);
    }
    let updated = replace_models_map(&text, provider_id, &updated_models)?;
    parse_to_serde_value::<Value>(&updated, &Default::default())
        .map_err(|err| format!("写入后解析失败：{err}"))?;
    let _ = create_snapshot(config_path, "model-selection", None);
    write_atomic_preserve(config_path, updated.as_bytes())?;
    Ok(hidden)
}

/// Remove a provider block while preserving the rest of the JSONC text.
pub fn remove_provider(
    config_path: &Path,
    provider_id: &str,
) -> Result<RemoveProviderResult, String> {
    let text =
        std::fs::read_to_string(config_path).map_err(|err| format!("读取配置失败：{err}"))?;
    let parsed = parse_to_ast(&text, &CollectOptions::default(), &ParseOptions::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let Some(AstValue::Object(root)) = parsed.value else {
        return Err("配置根节点不是对象".into());
    };

    let container = root
        .properties
        .iter()
        .find(|prop| prop.name.as_str() == "providers" || prop.name.as_str() == "provider")
        .ok_or("配置中没有 providers / provider 块")?;
    let AstValue::Object(object) = &container.value else {
        return Err("providers / provider 不是对象".into());
    };
    let Some(prop) = object
        .properties
        .iter()
        .find(|prop| prop.name.as_str() == provider_id)
    else {
        return Ok(RemoveProviderResult {
            path: config_path.to_string_lossy().to_string(),
            provider_id: provider_id.to_string(),
            removed: false,
            hash: sha256_hex(text.as_bytes()),
        });
    };

    let mut start = prop.range.start;
    let mut end = prop.range.end;
    let bytes = text.as_bytes();
    while start > 0 && bytes[start - 1].is_ascii_whitespace() {
        start -= 1;
    }
    if start > 0 && bytes[start - 1] == b',' {
        start -= 1;
    } else {
        let mut after = end;
        while after < bytes.len() && bytes[after].is_ascii_whitespace() {
            after += 1;
        }
        if after < bytes.len() && bytes[after] == b',' {
            end = after + 1;
        }
    }

    let mut updated = String::with_capacity(text.len());
    updated.push_str(&text[..start]);
    updated.push_str(&text[end..]);

    let check: Value = parse_to_serde_value(&updated, &Default::default())
        .map_err(|err| format!("删除后解析失败：{err}"))?;
    let still_there = check
        .get("providers")
        .or_else(|| check.get("provider"))
        .and_then(Value::as_object)
        .and_then(|object| object.get(provider_id))
        .is_some();
    if still_there {
        return Err("删除后厂商仍存在，已中止".into());
    }

    let _ = create_snapshot(config_path, "remove-provider", None);
    write_atomic_preserve(config_path, updated.as_bytes())?;
    Ok(RemoveProviderResult {
        path: config_path.to_string_lossy().to_string(),
        provider_id: provider_id.to_string(),
        removed: true,
        hash: sha256_hex(updated.as_bytes()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(id: &str, base_url: &str) -> ProviderDraft {
        ProviderDraft {
            id: id.into(),
            name: "Agnes".into(),
            base_url: base_url.into(),
            package: "@opencode/ai/providers/openai-compatible".into(),
            key_file: Some("~/.config/relay/keys/Agnes.key".into()),
            auth_style: "openai".into(),
            model: None,
            model_name: None,
        }
    }

    #[test]
    fn updates_existing_v2_provider_and_keeps_models() {
        let text = r#"{
  "providers": {
    "Agnes": {
      "name": "10 | Agnes AI",
      "package": "@opencode/ai/providers/openai-compatible",
      "settings": {
        "baseURL": "https://apihub.agnes-ai.com/v1",
        "apiKey": "{file:~/.config/relay/keys/Agnes.key}"
      },
      "models": {
        "agnes-3.0-flash": { "name": "Agnes 3.0 Flash" }
      }
    }
  }
}"#;
        let (updated, flavor) =
            update_provider_text(text, &draft("Agnes", "https://api.agnes-ai.cn/v1")).unwrap();
        assert_eq!(flavor, "v2");
        let value: Value = parse_to_serde_value(&updated, &Default::default()).unwrap();
        let provider = &value["providers"]["Agnes"];
        assert_eq!(
            provider["settings"]["baseURL"],
            "https://api.agnes-ai.cn/v1"
        );
        assert_eq!(provider["name"], "Agnes");
        assert_eq!(
            provider["models"]["agnes-3.0-flash"]["name"],
            "Agnes 3.0 Flash"
        );
        assert_eq!(
            provider["settings"]["apiKey"],
            "{file:~/.config/relay/keys/Agnes.key}"
        );
    }

    #[test]
    fn updates_existing_v1_provider_options() {
        let text = r#"{
  "provider": {
    "Agnes": {
      "name": "Agnes",
      "npm": "@ai-sdk/openai-compatible",
      "options": {
        "baseURL": "https://old.example.com/v1"
      }
    }
  }
}"#;
        let (updated, flavor) =
            update_provider_text(text, &draft("Agnes", "https://api.agnes-ai.cn/v1")).unwrap();
        assert_eq!(flavor, "v1");
        let value: Value = parse_to_serde_value(&updated, &Default::default()).unwrap();
        let provider = &value["provider"]["Agnes"];
        assert_eq!(provider["options"]["baseURL"], "https://api.agnes-ai.cn/v1");
        assert_eq!(
            provider["options"]["apiKey"],
            "{file:~/.config/relay/keys/Agnes.key}"
        );
    }

    fn info(id: &str) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            ..Default::default()
        }
    }

    fn build_temp(text: &str) -> tempfile::NamedTempFile {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(text.as_bytes()).unwrap();
        file
    }

    #[test]
    fn pinned_providers_keep_base_names_and_others_start_at_01() {
        let file = build_temp(
            r#"{
  "providers": {
    "opencode-go": { "name": "99 | OpenCode Go", "models": {} },
    "opencode": { "name": "98 | OpenCode", "models": {} },
    "beta": { "name": "01 | Beta", "models": {} },
    "alpha": { "name": "02 | Alpha", "models": {} }
  }
}"#,
        );
        // Frontend sends the list with the pinned `opencode-go` and `opencode`
        // first, then third parties in display order; third parties are all
        // numbered starting at 01. Both pinned providers keep their base names.
        reorder_providers(
            file.path(),
            &[
                "opencode-go".into(),
                "opencode".into(),
                "alpha".into(),
                "beta".into(),
            ],
        )
        .unwrap();
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert_eq!(
            value
                .pointer("/providers/opencode-go/name")
                .and_then(Value::as_str),
            Some("OpenCode Go")
        );
        assert_eq!(
            value
                .pointer("/providers/opencode/name")
                .and_then(Value::as_str),
            Some("OpenCode")
        );
        assert_eq!(
            value
                .pointer("/providers/alpha/name")
                .and_then(Value::as_str),
            Some("01 | Alpha")
        );
        assert_eq!(
            value
                .pointer("/providers/beta/name")
                .and_then(Value::as_str),
            Some("02 | Beta")
        );
    }

    #[test]
    fn builds_v2_provider() {
        let draft = ProviderDraft {
            id: "acme".into(),
            name: "Acme".into(),
            base_url: "https://api.acme.test/v1".into(),
            package: "@opencode/ai/providers/openai-compatible".into(),
            key_file: Some("~/.config/relay/keys/acme.key".into()),
            auth_style: "openai".into(),
            model: Some("fast".into()),
            model_name: None,
        };
        let value = provider_value(&draft, false);
        assert_eq!(
            value.get("package").and_then(Value::as_str),
            Some("@opencode/ai/providers/openai-compatible")
        );
        assert!(value.get("settings").is_some());
        assert!(value.get("providers").is_none());
        assert_eq!(
            value.pointer("/settings/apiKey").and_then(Value::as_str),
            Some("{file:~/.config/relay/keys/acme.key}")
        );
    }

    #[test]
    fn inserts_into_v2_and_v1_configs() {
        let draft = ProviderDraft {
            id: "acme".into(),
            name: "Acme".into(),
            base_url: "https://api.acme.test/v1".into(),
            package: "@opencode/ai/providers/openai-compatible".into(),
            key_file: Some("~/.config/relay/keys/acme.key".into()),
            auth_style: "openai".into(),
            model: Some("fast".into()),
            model_name: None,
        };
        let v2 = r#"{ "providers": { "one": { "name": "One", "models": {} } } }"#;
        let (updated, flavor) = insert_provider(v2, &draft).unwrap();
        assert_eq!(flavor, "v2");
        assert!(updated.contains("\"acme\""));
        let parsed: Value = parse_to_serde_value(&updated, &Default::default()).unwrap();
        assert!(parsed.pointer("/providers/acme/settings").is_some());

        let v1 = r#"{ "provider": { "one": { "name": "One", "models": {} } } }"#;
        let (updated, flavor) = insert_provider(v1, &draft).unwrap();
        assert_eq!(flavor, "v1");
        let parsed: Value = parse_to_serde_value(&updated, &Default::default()).unwrap();
        assert!(parsed.pointer("/provider/acme/options").is_some());
    }

    #[test]
    fn builds_v1_provider() {
        let draft = ProviderDraft {
            id: "acme".into(),
            name: "Acme".into(),
            base_url: "https://api.acme.test/v1".into(),
            package: "@opencode/ai/providers/openai-compatible".into(),
            key_file: Some("~/.config/relay/keys/acme.key".into()),
            auth_style: "openai".into(),
            model: Some("fast".into()),
            model_name: None,
        };
        let value = provider_value(&draft, true);
        assert_eq!(
            value.get("npm").and_then(Value::as_str),
            Some("@ai-sdk/openai-compatible")
        );
        assert!(value.get("options").is_some());
        assert!(value.get("settings").is_none());
    }

    #[test]
    fn removes_provider_and_keeps_rest() {
        let file = build_temp(
            r#"{
  // keep this comment
  "model": "acme/fast",
  "providers": {
    "acme": { "name": "Acme" },
    "other": { "name": "Other" }
  }
}"#,
        );
        let result = remove_provider(file.path(), "acme").unwrap();
        assert!(result.removed);
        let text = std::fs::read_to_string(file.path()).unwrap();
        assert!(text.contains("// keep this comment"));
        assert!(!text.contains("\"acme\""));
        assert!(text.contains("\"other\""));
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert!(value.pointer("/providers/acme").is_none());
        assert!(value.pointer("/providers/other").is_some());
    }

    #[test]
    fn removes_last_provider_cleanly() {
        let file = build_temp(r#"{ "provider": { "acme": { "name": "Acme" } } }"#);
        remove_provider(file.path(), "acme").unwrap();
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert!(value
            .pointer("/provider")
            .unwrap()
            .as_object()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn applies_models_to_existing_block() {
        let file = build_temp(
            r#"{
  "providers": {
    "acme": {
      "name": "Acme",
      "models": {
        "fast": { "name": "Fast" }
      }
    }
  }
}"#,
        );
        let ids = vec![info("fast"), info("slow"), info("coder")];
        let added = apply_models(file.path(), "acme", &ids).unwrap();
        assert_eq!(added, 2);
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert_eq!(
            value
                .pointer("/providers/acme/models")
                .unwrap()
                .as_object()
                .unwrap()
                .len(),
            3
        );
        assert!(value.pointer("/providers/acme/models/slow").is_some());
    }

    #[test]
    fn applies_models_when_block_missing() {
        let file = build_temp(
            r#"{
  // keep me
  "provider": {
    "acme": { "name": "Acme" }
  }
}"#,
        );
        let ids = vec![info("fast"), info("slow")];
        assert_eq!(apply_models(file.path(), "acme", &ids).unwrap(), 2);
        let text = std::fs::read_to_string(file.path()).unwrap();
        assert!(text.contains("// keep me"));
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert_eq!(
            value
                .pointer("/provider/acme/models")
                .unwrap()
                .as_object()
                .unwrap()
                .len(),
            2
        );
        assert!(value.pointer("/provider/acme/models/fast").is_some());
    }

    #[test]
    fn applies_models_to_empty_block() {
        let file = build_temp(r#"{ "providers": { "acme": { "name": "Acme", "models": {} } } }"#);
        assert_eq!(
            apply_models(file.path(), "acme", &[info("fast"), info("slow")]).unwrap(),
            2
        );
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert_eq!(
            value
                .pointer("/providers/acme/models")
                .unwrap()
                .as_object()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn writes_metadata_and_puts_free_models_first() {
        let file = build_temp(r#"{ "providers": { "acme": { "name": "Acme", "models": {} } } }"#);
        let models = vec![
            ModelInfo {
                id: "paid".into(),
                context: Some(128000),
                output: Some(8192),
                cost_input: Some(3.0),
                cost_output: Some(15.0),
                cost_cache_read: Some(0.3),
                ..Default::default()
            },
            ModelInfo {
                id: "free".into(),
                context: Some(64000),
                output: Some(4096),
                cost_input: Some(0.0),
                cost_output: Some(0.0),
                ..Default::default()
            },
        ];
        apply_models(file.path(), "acme", &models).unwrap();
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        let map = value
            .pointer("/providers/acme/models")
            .unwrap()
            .as_object()
            .unwrap();
        let keys: Vec<&String> = map.keys().collect();
        assert_eq!(keys[0], "free");
        assert_eq!(map["free"]["limit"]["context"], 64000);
        assert_eq!(map["free"]["cost"]["input"], 0.0);
        assert_eq!(map["paid"]["limit"]["output"], 8192);
        assert_eq!(map["paid"]["cost"]["output"], 15.0);
        assert_eq!(map["paid"]["cost"]["cache"]["read"], 0.3);
        // Newly discovered models stay disabled until the user selects them.
        assert_eq!(map["free"]["disabled"], true);
        assert_eq!(map["paid"]["disabled"], true);
    }

    #[test]
    fn formats_models_one_per_line_with_disabled_first() {
        let file = build_temp(r#"{ "providers": { "acme": { "name": "Acme", "models": {} } } }"#);
        let models = vec![
            ModelInfo {
                id: "paid".into(),
                context: Some(64000),
                cost_input: Some(1.0),
                cost_output: Some(2.0),
                ..Default::default()
            },
            ModelInfo {
                id: "free".into(),
                context: Some(32000),
                cost_input: Some(0.0),
                cost_output: Some(0.0),
                ..Default::default()
            },
        ];
        apply_models(file.path(), "acme", &models).unwrap();
        let text = std::fs::read_to_string(file.path()).unwrap();
        let paid = text
            .lines()
            .find(|line| line.contains("\"paid\":"))
            .unwrap();
        let free = text
            .lines()
            .find(|line| line.contains("\"free\":"))
            .unwrap();
        assert!(paid.contains("{ \"disabled\": true, \"name\":"));
        assert!(paid.contains("\"limit\":"));
        assert!(free.contains("{ \"disabled\": true, \"name\":"));
        assert_eq!(text.matches("\"disabled\": true").count(), 2);
        assert!(!text.contains("\"paid\": {\n"));
    }

    #[test]
    fn adds_disabled_entries_with_metadata() {
        let file = build_temp(r#"{ "providers": { "acme": { "name": "Acme", "models": {} } } }"#);
        let info = ModelInfo {
            id: "m".into(),
            name: Some("Model M".into()),
            context: Some(1000),
            output: Some(100),
            cost_input: Some(0.5),
            cost_output: Some(1.5),
            ..Default::default()
        };
        let added = add_disabled_models(file.path(), "acme", &[info]).unwrap();
        assert_eq!(added, 1);
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert_eq!(
            value.pointer("/providers/acme/models/m/disabled"),
            Some(&Value::Bool(true))
        );
        assert_eq!(
            value.pointer("/providers/acme/models/m/limit/context"),
            Some(&serde_json::json!(1000))
        );
        assert_eq!(
            value.pointer("/providers/acme/models/m/cost/input"),
            Some(&serde_json::json!(0.5))
        );
        assert!(value
            .pointer("/providers/acme/models/m/__relay_hidden")
            .is_none());
    }

    #[test]
    fn disable_model_sets_flag_and_keeps_metadata() {
        let file = build_temp(
            r#"{ "providers": { "acme": { "name": "Acme", "models": {
                "good": { "name": "Good", "disabled": false },
                "bad": { "name": "Bad", "cost": { "input": 1.0 } }
            } } } }"#,
        );
        disable_model(file.path(), "acme", "bad").unwrap();
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert_eq!(
            value.pointer("/providers/acme/models/bad/disabled"),
            Some(&Value::Bool(true))
        );
        // untouched sibling keeps its state
        assert_eq!(
            value.pointer("/providers/acme/models/good/disabled"),
            Some(&Value::Bool(false))
        );
        // metadata preserved
        assert_eq!(
            value.pointer("/providers/acme/models/bad/cost/input"),
            Some(&serde_json::json!(1.0))
        );
    }

    #[test]
    fn disable_model_creates_stub_for_unknown_model() {
        let file = build_temp(r#"{ "providers": { "acme": { "name": "Acme", "models": {} } } }"#);
        disable_model(file.path(), "acme", "never-seen").unwrap();
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert_eq!(
            value.pointer("/providers/acme/models/never-seen/disabled"),
            Some(&Value::Bool(true))
        );
    }

    #[test]
    fn remove_model_deletes_only_target_entry() {
        let file = build_temp(
            r#"{ "providers": { "acme": { "name": "Acme", "models": {
                "good": { "name": "Good" },
                "bad": { "name": "Bad", "disabled": true }
            } } } }"#,
        );
        assert!(remove_model(file.path(), "acme", "bad").unwrap());
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert!(value.pointer("/providers/acme/models/bad").is_none());
        assert_eq!(
            value.pointer("/providers/acme/models/good/name"),
            Some(&Value::String("Good".into()))
        );
        assert!(!remove_model(file.path(), "acme", "bad").unwrap());
        assert_eq!(
            remove_models(
                file.path(),
                "acme",
                &["good".to_string(), "missing".to_string()]
            )
            .unwrap(),
            1
        );
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert!(value.pointer("/providers/acme/models/good").is_none());
    }

    #[test]
    fn apply_models_keeps_existing_visibility() {
        let file = build_temp(
            r#"{ "providers": { "acme": { "name": "Acme", "models": {
                "free": { "name": "Free", "disabled": false },
                "paid": { "name": "Paid", "disabled": true }
            } } } }"#,
        );
        let models = vec![
            ModelInfo {
                id: "free".into(),
                cost_input: Some(0.0),
                cost_output: Some(0.0),
                ..Default::default()
            },
            ModelInfo {
                id: "paid".into(),
                cost_input: Some(1.0),
                cost_output: Some(2.0),
                ..Default::default()
            },
        ];
        apply_models(file.path(), "acme", &models).unwrap();
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert_eq!(
            value.pointer("/providers/acme/models/free/disabled"),
            Some(&Value::Bool(false))
        );
        assert_eq!(
            value.pointer("/providers/acme/models/paid/disabled"),
            Some(&Value::Bool(true))
        );
    }

    #[test]
    fn selection_enables_and_hides_models() {
        let file = build_temp(
            r#"{ "providers": { "acme": { "name": "Acme", "models": {
                "free": { "name": "Free", "cost": { "input": 0, "output": 0 } },
                "paid": { "name": "Paid", "cost": { "input": 1, "output": 2 }, "__relay": { "billing": "paid", "newModel": true } }
            } } } }"#,
        );
        let hidden = set_model_selection(file.path(), "acme", &["paid".into()]).unwrap();
        assert_eq!(hidden, 1);
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert_eq!(
            value.pointer("/providers/acme/models/free/disabled"),
            Some(&Value::Bool(true))
        );
        assert_eq!(
            value.pointer("/providers/acme/models/paid/disabled"),
            Some(&Value::Bool(false))
        );
        assert_eq!(
            value.pointer("/providers/acme/models/paid/__relay/billing"),
            Some(&Value::String("paid".into())),
            "保存选择必须保留配置元数据"
        );
    }

    #[test]
    fn canonicalizes_sensenova_deepseek_alias() {
        let file = build_temp(
            r#"{ "providers": { "sensenova": { "name": "Sensenova", "models": {
                "deepseek-flash": { "name": "deepseek-flash", "disabled": false },
                "deepseek-v4-flash": { "name": "deepseek-v4-flash", "disabled": true }
            } } } }"#,
        );
        let mut info = info("deepseek-flash");
        info.name = Some("deepseek-flash".into());
        info.context = Some(1048576);
        info.cost_input = Some(0.0);
        info.cost_output = Some(0.0);
        apply_models(file.path(), "sensenova", &[info.clone()]).unwrap();

        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert!(value
            .pointer("/providers/sensenova/models/deepseek-flash")
            .is_none());
        assert_eq!(
            value
                .pointer("/providers/sensenova/models/deepseek-v4.1-flash/modelID")
                .and_then(Value::as_str),
            Some("deepseek-flash")
        );
        assert_eq!(
            value
                .pointer("/providers/sensenova/models/deepseek-v4.1-flash/name")
                .and_then(Value::as_str),
            Some("DeepSeek V4.1 Flash")
        );
        assert_eq!(
            value.pointer("/providers/sensenova/models/deepseek-v4.1-flash/disabled"),
            Some(&Value::Bool(false))
        );

        // Re-applying the upstream catalog must not recreate the old key.
        let added = apply_models(file.path(), "sensenova", &[info]).unwrap();
        assert_eq!(added, 0);
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert!(value
            .pointer("/providers/sensenova/models/deepseek-flash")
            .is_none());
        assert!(value
            .pointer("/providers/sensenova/models/deepseek-v4.1-flash")
            .is_some());
    }

    #[test]
    fn reorders_by_prefixing_name() {
        let file = build_temp(
            r#"{
  // keep this comment
  "provider": {
    "beta": { "name": "Beta" },
    "alpha": { "npm": "@ai-sdk/openai" }
  }
}"#,
        );
        reorder_providers(file.path(), &["alpha".into(), "beta".into()]).unwrap();
        let text = std::fs::read_to_string(file.path()).unwrap();
        assert!(text.contains("// keep this comment"));
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert_eq!(
            value
                .pointer("/provider/alpha/name")
                .and_then(Value::as_str),
            Some("01 | alpha")
        );
        assert_eq!(
            value.pointer("/provider/beta/name").and_then(Value::as_str),
            Some("02 | Beta")
        );

        reorder_providers(file.path(), &["beta".into(), "alpha".into()]).unwrap();
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert_eq!(
            value.pointer("/provider/beta/name").and_then(Value::as_str),
            Some("01 | Beta")
        );
        assert_eq!(
            value
                .pointer("/provider/alpha/name")
                .and_then(Value::as_str),
            Some("02 | alpha")
        );
    }

    #[test]
    fn reorders_model_keys() {
        let file = build_temp(
            r#"{
  // keep this comment
  "providers": {
    "acme": {
      "models": {
        "m-one": { "name": "One" },
        "m-two": { "name": "Two" },
        "m-three": { "name": "Three" }
      }
    }
  }
}"#,
        );
        reorder_models(
            file.path(),
            "acme",
            &["m-three".into(), "m-one".into(), "m-two".into()],
        )
        .unwrap();
        let text = std::fs::read_to_string(file.path()).unwrap();
        assert!(text.contains("// keep this comment"));
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        let models = value
            .pointer("/providers/acme/models")
            .and_then(Value::as_object)
            .unwrap();
        let keys: Vec<&String> = models.keys().collect();
        assert_eq!(
            keys,
            vec!["m-three", "m-one", "m-two"],
            "model key order should follow the requested order"
        );
        assert_eq!(
            models["m-two"].get("name").and_then(Value::as_str),
            Some("Two"),
            "entry contents must be preserved"
        );

        // Unknown ids are ignored; omitted ids fall back to the end in their
        // original order.
        reorder_models(file.path(), "acme", &["m-two".into(), "ghost".into()]).unwrap();
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        let models = value
            .pointer("/providers/acme/models")
            .and_then(Value::as_object)
            .unwrap();
        let keys: Vec<&String> = models.keys().collect();
        assert_eq!(keys, vec!["m-two", "m-three", "m-one"]);
    }
}
