//! V1 → V2 config migration.
//!
//! Only the `provider` container and its nested entries are converted. OpenCode
//! V2 accepts V1 fields at the top level, so leaving `agent`, `command`, `mcp`,
//! etc. untouched keeps the migration small and reversible.

use crate::store::sha256_hex;
use crate::writeback::{create_snapshot, unified_diff, write_atomic_preserve};
use jsonc_parser::parse_to_serde_value;
use serde::Serialize;
use serde_json::{Map, Value};
use std::path::Path;

const V1_TOP_LEVEL: [&str; 12] = [
    "agent",
    "command",
    "permission",
    "plugin",
    "snapshot",
    "attachment",
    "reference",
    "skills",
    "autoupdate",
    "small_model",
    "enabled_providers",
    "disabled_providers",
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversionPreview {
    pub path: String,
    pub current_flavor: String,
    pub target_flavor: String,
    pub provider_count: usize,
    pub model_count: usize,
    pub changed: bool,
    pub before_hash: String,
    pub diff: String,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversionResult {
    pub path: String,
    pub snapshot_id: Option<String>,
    pub flavor: String,
    pub hash: String,
    pub changed: bool,
    pub warnings: Vec<String>,
}

struct Build {
    before: String,
    after: String,
    current: String,
    providers: usize,
    models: usize,
    warnings: Vec<String>,
    hash: String,
}

fn detect_flavor(root: &Map<String, Value>) -> &'static str {
    match (
        root.get("providers").and_then(Value::as_object),
        root.get("provider").and_then(Value::as_object),
    ) {
        (Some(_), Some(_)) => "mixed",
        (Some(_), None) => "v2",
        (None, Some(_)) => "v1",
        (None, None) => "unknown",
    }
}

fn to_v2_package(npm: &str) -> String {
    let npm = npm.trim();
    if npm.starts_with("aisdk:") || npm.starts_with("@opencode/") || npm.starts_with("file://") {
        npm.to_string()
    } else {
        format!("aisdk:{npm}")
    }
}

fn convert_cost(value: &Value) -> Value {
    let Some(cost) = value.as_object() else {
        return value.clone();
    };
    let mut out = cost.clone();
    let mut cache = out
        .get("cache")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (from, to) in [("cache_read", "read"), ("cache_write", "write")] {
        if let Some(value) = out.remove(from) {
            cache.entry(to).or_insert(value);
        }
    }
    if !cache.is_empty() {
        out.insert("cache".into(), Value::Object(cache));
    }
    Value::Object(out)
}

fn convert_variants(value: &Value) -> Value {
    let Some(object) = value.as_object() else {
        return value.clone();
    };
    let mut array = Vec::with_capacity(object.len());
    for (name, entry) in object {
        let mut variant = entry.as_object().cloned().unwrap_or_default();
        if let Some(options) = variant.remove("options") {
            variant.entry("settings").or_insert(options);
        }
        variant.insert("id".into(), Value::String(name.clone()));
        array.push(Value::Object(variant));
    }
    Value::Array(array)
}

fn model_to_v2(id: &str, value: &Value, warnings: &mut Vec<String>) -> Value {
    let Some(object) = value.as_object() else {
        warnings.push(format!("模型 `{id}` 不是对象，已保留原样"));
        return value.clone();
    };

    // Pre-merge the fields that collapse into other keys.
    let mut capabilities = object
        .get("capabilities")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(Value::Bool(tools)) = object.get("tool_call") {
        capabilities.insert("tools".into(), Value::Bool(*tools));
    }
    if let Some(modalities) = object.get("modalities").and_then(Value::as_object) {
        if let Some(input) = modalities.get("input") {
            capabilities.insert("input".into(), input.clone());
        }
        if let Some(output) = modalities.get("output") {
            capabilities.insert("output".into(), output.clone());
        }
    }
    let mut settings = object
        .get("settings")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(options) = object.get("options").and_then(Value::as_object) {
        for (key, value) in options {
            settings.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }

    let mut out = Map::new();
    let mut capabilities_done = false;
    let mut settings_done = false;
    for (key, value) in object {
        match key.as_str() {
            "id" => {
                out.insert("modelID".into(), value.clone());
            }
            "tool_call" | "modalities" => {
                if !capabilities_done {
                    if !capabilities.is_empty() {
                        out.insert("capabilities".into(), Value::Object(capabilities.clone()));
                    }
                    capabilities_done = true;
                }
            }
            "capabilities" => {
                if !capabilities_done {
                    out.insert("capabilities".into(), Value::Object(capabilities.clone()));
                    capabilities_done = true;
                }
            }
            "cost" => {
                out.insert("cost".into(), convert_cost(value));
            }
            "options" | "settings" => {
                if !settings_done {
                    if !settings.is_empty() {
                        out.insert("settings".into(), Value::Object(settings.clone()));
                    }
                    settings_done = true;
                }
            }
            "variants" => {
                out.insert("variants".into(), convert_variants(value));
            }
            "release_date" => {
                out.insert("releaseDate".into(), value.clone());
            }
            "status" => match value.as_str() {
                Some("deprecated") => {
                    out.insert("disabled".into(), Value::Bool(true));
                }
                Some(status) => warnings.push(format!(
                    "模型 `{id}` 的 status `{status}` 在 V2 无等价字段，已移除"
                )),
                None => {}
            },
            "attachment" | "reasoning" | "temperature" | "experimental" | "interleaved" => {
                warnings.push(format!(
                    "模型 `{id}` 的 V1 字段 `{key}` 在 V2 无等价字段，已移除"
                ));
            }
            _ => {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    if !capabilities_done && !capabilities.is_empty() {
        out.insert("capabilities".into(), Value::Object(capabilities));
    }
    if !settings_done && !settings.is_empty() {
        out.insert("settings".into(), Value::Object(settings));
    }
    Value::Object(out)
}

fn provider_to_v2(id: &str, value: &Value, warnings: &mut Vec<String>) -> Value {
    let Some(object) = value.as_object() else {
        warnings.push(format!("厂商 `{id}` 不是对象，已保留原样"));
        return value.clone();
    };

    let mut settings = object
        .get("settings")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(api) = object.get("api").and_then(Value::as_str) {
        settings
            .entry("baseURL")
            .or_insert_with(|| Value::String(api.to_string()));
    }
    if let Some(options) = object.get("options").and_then(Value::as_object) {
        if options.contains_key("headers") || options.contains_key("body") {
            warnings.push(format!(
                "厂商 `{id}` 的 options 含 headers/body；已合并到 settings，请确认请求行为"
            ));
        }
        for (key, value) in options {
            settings.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }

    let mut out = Map::new();
    let mut settings_done = false;
    for (key, value) in object {
        match key.as_str() {
            "npm" => {
                if let Some(npm) = value.as_str() {
                    out.insert("package".into(), Value::String(to_v2_package(npm)));
                }
                if !settings_done {
                    if !settings.is_empty() {
                        out.insert("settings".into(), Value::Object(settings.clone()));
                    }
                    settings_done = true;
                }
            }
            "api" | "options" | "settings" => {
                if !settings_done {
                    if !settings.is_empty() {
                        out.insert("settings".into(), Value::Object(settings.clone()));
                    }
                    settings_done = true;
                }
            }
            "models" => {
                if !settings_done && !settings.is_empty() {
                    out.insert("settings".into(), Value::Object(settings.clone()));
                    settings_done = true;
                }
                if let Some(models) = value.as_object() {
                    let mut converted = Map::new();
                    for (model_id, model) in models {
                        converted.insert(model_id.clone(), model_to_v2(model_id, model, warnings));
                    }
                    out.insert("models".into(), Value::Object(converted));
                } else {
                    out.insert("models".into(), value.clone());
                }
            }
            "id" | "whitelist" | "blacklist" => {
                warnings.push(format!(
                    "厂商 `{id}` 的 V1 字段 `{key}` 在 V2 无等价字段，已移除"
                ));
            }
            _ => {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    if !settings_done && !settings.is_empty() {
        out.insert("settings".into(), Value::Object(settings));
    }
    Value::Object(out)
}

fn build(path: &Path) -> Result<Build, String> {
    let before = std::fs::read_to_string(path).map_err(|err| format!("读取配置失败：{err}"))?;
    let hash = sha256_hex(before.as_bytes());
    let value: Value = parse_to_serde_value(&before, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let root = value.as_object().ok_or("配置根节点不是对象")?;
    let current = detect_flavor(root).to_string();

    if current == "v2" {
        return Ok(Build {
            before: before.clone(),
            after: before,
            current,
            providers: root
                .get("providers")
                .and_then(Value::as_object)
                .map(Map::len)
                .unwrap_or(0),
            models: 0,
            warnings: Vec::new(),
            hash,
        });
    }
    if current == "mixed" {
        let v1_empty = root
            .get("provider")
            .and_then(Value::as_object)
            .map(Map::is_empty)
            .unwrap_or(true);
        let v2_empty = root
            .get("providers")
            .and_then(Value::as_object)
            .map(Map::is_empty)
            .unwrap_or(true);
        if !v1_empty && !v2_empty {
            return Err("配置同时存在非空的 `provider` 和 `providers`，请先人工合并".into());
        }
    }
    if current == "unknown" {
        return Err("配置中没有 `provider` 或 `providers` 块".into());
    }

    let mut warnings =
        vec!["迁移会重写该文件：注释与原有排版会丢失；写入前已创建快照，可回滚。".to_string()];

    let existing_v2 = root
        .get("providers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let v1 = root
        .get("provider")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    let mut combined = Map::new();
    let mut model_count = 0usize;
    for (id, provider) in &v1 {
        let converted = provider_to_v2(id, provider, &mut warnings);
        model_count += converted
            .get("models")
            .and_then(Value::as_object)
            .map(Map::len)
            .unwrap_or(0);
        combined.insert(id.clone(), converted);
    }
    for (id, provider) in existing_v2 {
        combined.insert(id, provider);
    }

    let provider_count = combined.len();
    let mut output = Map::new();
    for (key, value) in root {
        if key == "provider" {
            output.insert("providers".into(), Value::Object(combined.clone()));
        } else if key == "providers" {
            continue;
        } else {
            output.insert(key.clone(), value.clone());
        }
    }
    if !output.contains_key("providers") {
        output.insert("providers".into(), Value::Object(combined));
    }

    for key in V1_TOP_LEVEL {
        if output.contains_key(key) {
            warnings.push(format!(
                "顶层 `{key}` 仍是 V1 写法；V2 兼容读取，可保留，也可交给 OpenCode 迁移。"
            ));
        }
    }
    if let Some(mcp) = output.get("mcp").and_then(Value::as_object) {
        if !mcp.contains_key("servers") {
            warnings
                .push("顶层 `mcp` 仍是 V1 写法（服务直接在 mcp 下）；V2 兼容读取，可保留。".into());
        }
    }

    let after = format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(output))
            .map_err(|err| format!("序列化失败：{err}"))?
    );
    parse_to_serde_value::<Value>(&after, &Default::default())
        .map_err(|err| format!("迁移结果无法解析：{err}"))?;

    Ok(Build {
        before,
        after,
        current,
        providers: provider_count,
        models: model_count,
        warnings,
        hash,
    })
}

/// Preview a V1 → V2 migration without touching the file.
pub fn preview_conversion(path: &Path, target: &str) -> Result<ConversionPreview, String> {
    if target != "v2" {
        return Err("当前只支持 V1 → V2 迁移；V2 → V1 为有损转换，未开放".into());
    }
    let build = build(path)?;
    let changed = build.before != build.after;
    let diff = if changed {
        unified_diff(&build.before, &build.after, path)
    } else {
        String::new()
    };
    Ok(ConversionPreview {
        path: path.to_string_lossy().to_string(),
        current_flavor: build.current,
        target_flavor: "v2".into(),
        provider_count: build.providers,
        model_count: build.models,
        changed,
        before_hash: build.hash,
        diff,
        warnings: build.warnings,
    })
}

/// Apply the V1 → V2 migration. Creates a snapshot first.
pub fn apply_conversion(
    path: &Path,
    target: &str,
    expected_hash: Option<&str>,
) -> Result<ConversionResult, String> {
    if target != "v2" {
        return Err("当前只支持 V1 → V2 迁移；V2 → V1 为有损转换，未开放".into());
    }
    let build = build(path)?;
    if let Some(expected) = expected_hash {
        if expected != build.hash {
            return Err("配置在预览后被修改，请重新预览".into());
        }
    }
    let changed = build.before != build.after;
    let hash = sha256_hex(build.after.as_bytes());
    if !changed {
        return Ok(ConversionResult {
            path: path.to_string_lossy().to_string(),
            snapshot_id: None,
            flavor: "v2".into(),
            hash,
            changed: false,
            warnings: build.warnings,
        });
    }

    let snapshot_id = create_snapshot(path, "convert-v1-to-v2", None)?;
    write_atomic_preserve(path, build.after.as_bytes())?;
    Ok(ConversionResult {
        path: path.to_string_lossy().to_string(),
        snapshot_id: Some(snapshot_id),
        flavor: "v2".into(),
        hash,
        changed: true,
        warnings: build.warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_temp(text: &str) -> tempfile::NamedTempFile {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(text.as_bytes()).unwrap();
        file
    }

    #[test]
    fn converts_provider_container_and_models() {
        let file = build_temp(
            r#"{
  "$schema": "https://opencode.ai/config.json",
  "model": "acme/fast",
  "provider": {
    "acme": {
      "name": "Acme",
      "npm": "@ai-sdk/openai-compatible",
      "api": "https://api.acme.test/v1",
      "options": { "apiKey": "{env:ACME_API_KEY}" },
      "models": {
        "fast": {
          "name": "Fast",
          "id": "acme-fast",
          "tool_call": true,
          "modalities": { "input": ["text"], "output": ["text"] },
          "cost": { "input": 1, "output": 2, "cache_read": 0.1 },
          "release_date": "2026-01-01",
          "status": "deprecated",
          "options": { "temperature": 0.2 }
        }
      }
    }
  }
}"#,
        );
        let result = apply_conversion(file.path(), "v2", None).unwrap();
        assert!(result.changed);
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert!(value.get("provider").is_none());
        let provider = &value["providers"]["acme"];
        assert_eq!(
            provider["package"].as_str(),
            Some("aisdk:@ai-sdk/openai-compatible")
        );
        assert_eq!(
            provider["settings"]["baseURL"].as_str(),
            Some("https://api.acme.test/v1")
        );
        assert_eq!(
            provider["settings"]["apiKey"].as_str(),
            Some("{env:ACME_API_KEY}")
        );
        let model = &provider["models"]["fast"];
        assert_eq!(model["modelID"].as_str(), Some("acme-fast"));
        assert_eq!(model["capabilities"]["tools"].as_bool(), Some(true));
        assert_eq!(model["disabled"].as_bool(), Some(true));
        assert_eq!(model["cost"]["cache"]["read"].as_f64(), Some(0.1));
        assert_eq!(model["releaseDate"].as_str(), Some("2026-01-01"));
        assert!(model.get("tool_call").is_none());
    }

    #[test]
    fn leaves_v2_config_unchanged() {
        let file = build_temp(r#"{ "providers": { "acme": { "name": "Acme" } } }"#);
        let preview = preview_conversion(file.path(), "v2").unwrap();
        assert!(!preview.changed);
        let result = apply_conversion(file.path(), "v2", None).unwrap();
        assert!(!result.changed);
        assert!(result.snapshot_id.is_none());
    }

    #[test]
    fn converts_variants_object_to_array() {
        let file = build_temp(
            r#"{ "provider": { "acme": { "models": { "m": { "variants": { "high": { "options": { "reasoningEffort": "high" } } } } } } } }"#,
        );
        apply_conversion(file.path(), "v2", None).unwrap();
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        let variants = value["providers"]["acme"]["models"]["m"]["variants"]
            .as_array()
            .unwrap();
        assert_eq!(variants.len(), 1);
        assert_eq!(variants[0]["id"].as_str(), Some("high"));
        assert_eq!(
            variants[0]["settings"]["reasoningEffort"].as_str(),
            Some("high")
        );
    }

    #[test]
    fn detects_conflicting_shapes() {
        let file = build_temp(r#"{ "provider": { "a": {} }, "providers": { "b": {} } }"#);
        assert!(preview_conversion(file.path(), "v2").is_err());
    }
}
