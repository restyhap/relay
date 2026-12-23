use crate::types::*;
use jsonc_parser::parse_to_serde_value;
use serde_json::{Map, Value};

/// Refuse to parse absurdly large configs. OpenCode configs are usually < 200 KB.
const MAX_BYTES: u64 = 8 * 1024 * 1024;

/// Mark providers whose key is present in the encrypted vault.
pub fn apply_vault_keys(summary: &mut ConfigSummary, ids: &std::collections::HashSet<String>) {
    for provider in &mut summary.providers {
        if ids.contains(&provider.id) && provider.auth_ok != Some(true) {
            provider.auth = crate::types::AuthKind::Vault;
            provider.auth_ok = Some(true);
            provider.auth_hint = Some("secrets.vault".into());
            provider.auth_ref = None;
        }
    }
}

/// Read and summarize a config file. Missing files return an empty summary.
pub fn scan(file: &ConfigFile) -> ConfigSummary {
    if !file.exists {
        return ConfigSummary::empty(file.clone(), Some(format!("文件不存在：{}", file.path)));
    }
    if file.size > MAX_BYTES {
        return ConfigSummary::empty(
            file.clone(),
            Some(format!(
                "文件超过 {} MB，已跳过解析",
                MAX_BYTES / 1024 / 1024
            )),
        );
    }
    match std::fs::read_to_string(&file.path) {
        Ok(text) => scan_text(file.clone(), &text),
        Err(err) => ConfigSummary::empty(file.clone(), Some(format!("读取失败：{err}"))),
    }
}

/// Parse JSONC text and extract a redacted provider/model summary.
pub fn scan_text(file: ConfigFile, text: &str) -> ConfigSummary {
    let root: Value = match parse_to_serde_value::<Value>(text, &Default::default()) {
        Ok(value) => value,
        Err(err) => return ConfigSummary::empty(file, Some(format!("JSONC 解析失败：{err}"))),
    };

    let Some(root_obj) = root.as_object() else {
        return ConfigSummary::empty(file, Some("配置根节点不是对象".into()));
    };

    let mut warnings: Vec<Warning> = Vec::new();
    let schema = root_obj
        .get("$schema")
        .and_then(Value::as_str)
        .map(str::to_string);
    let default_model = root_obj
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);

    let empty_providers = Map::new();
    let (providers, schema_version) = {
        match (
            root_obj.get("providers").and_then(Value::as_object),
            root_obj.get("provider").and_then(Value::as_object),
        ) {
            (Some(v2), Some(_)) => {
                warnings.push(Warning::warn(
                    "both-provider-shapes",
                    "同时存在 V2 的 `providers` 与 V1 的 `provider`；当前按 V2 解析。",
                ));
                (v2, SchemaVersion::V2)
            }
            (Some(v2), None) => (v2, SchemaVersion::V2),
            (None, Some(v1)) => (v1, SchemaVersion::V1),
            (None, None) => {
                warnings.push(Warning::info(
                    "no-providers",
                    "配置中没有 `providers`（V2）或 `provider`（V1）字段；OpenCode 会使用 models.dev 内置目录。需要自定义厂商时可补全空块。",
                ));
                (&empty_providers, SchemaVersion::Unknown)
            }
        }
    };

    let mut summaries = Vec::with_capacity(providers.len());
    for (id, value) in providers {
        summaries.push(parse_provider(id, value, schema_version, &mut warnings));
    }

    let model_count = summaries.iter().map(|p| p.model_count).sum();
    let enabled_model_count = summaries.iter().map(|p| p.enabled_model_count).sum();
    let stats = Stats {
        provider_count: summaries.len(),
        model_count,
        enabled_model_count,
        disabled_model_count: model_count.saturating_sub(enabled_model_count),
    };

    ConfigSummary {
        file,
        schema,
        schema_version,
        default_model,
        providers: summaries,
        warnings,
        stats,
        parse_error: None,
    }
}

fn parse_provider(
    id: &str,
    value: &Value,
    version: SchemaVersion,
    warnings: &mut Vec<Warning>,
) -> ProviderSummary {
    let Some(obj) = value.as_object() else {
        warnings.push(
            Warning::warn("provider-not-object", format!("provider `{id}` 不是对象"))
                .with_subject(id),
        );
        return ProviderSummary {
            id: id.to_string(),
            name: None,
            package: None,
            npm: None,
            base_url: None,
            auth: AuthKind::None,
            auth_hint: None,
            auth_ref: None,
            auth_ok: None,
            model_count: 0,
            enabled_model_count: 0,
            headers_count: 0,
            raw_keys: Vec::new(),
            models: Vec::new(),
        };
    };

    let name = obj.get("name").and_then(Value::as_str).map(str::to_string);
    let package = obj
        .get("package")
        .and_then(Value::as_str)
        .map(str::to_string);
    let npm = obj.get("npm").and_then(Value::as_str).map(str::to_string);

    let settings = obj.get("settings").and_then(Value::as_object);
    let options = obj.get("options").and_then(Value::as_object);
    let container = settings.or(options);
    let container_key = if settings.is_some() {
        "settings"
    } else if options.is_some() {
        "options"
    } else {
        ""
    };

    let base_url = container
        .and_then(|c| c.get("baseURL").or_else(|| c.get("baseUrl")))
        .and_then(Value::as_str)
        .map(str::to_string);

    let auth_info = detect_auth(obj, container, container_key);
    // A local Relay gateway key ("relay") is not a secret — don't warn on it.
    let is_local_gateway = base_url
        .as_deref()
        .map(|url| url.contains("127.0.0.1") || url.contains("localhost") || url.contains("[::1]"))
        .unwrap_or(false);
    if auth_info.kind == AuthKind::Plain && !is_local_gateway {
        warnings.push(
            Warning::warn(
                "plaintext-key",
                format!(
                    "provider `{id}` 中存在明文 API Key（值已隐藏），建议改用 {{file:...}} 或 {{env:...}}。"
                ),
            )
            .with_subject(id),
        );
    }
    if let (Some(reference), Some(false)) = (&auth_info.reference, auth_info.ok) {
        warnings.push(
            Warning::warn(
                "auth-missing",
                format!("provider `{id}` 的凭证引用不存在：{reference}"),
            )
            .with_subject(id),
        );
    }

    let headers_count = obj
        .get("headers")
        .and_then(Value::as_object)
        .map(Map::len)
        .unwrap_or(0);

    let models = obj
        .get("models")
        .and_then(Value::as_object)
        .map(|models| {
            models
                .iter()
                .filter(|(_, model)| {
                    // Relay-only hide markers for OpenCode's built-in catalog.
                    model.get("__relay_hidden").and_then(Value::as_bool) != Some(true)
                })
                .map(|(model_id, model)| parse_model(model_id, model))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    if models.is_empty() {
        warnings.push(
            Warning::info(
                "provider-no-models",
                format!(
                    "provider `{id}` 没有 models；{} 自定义 provider 需要显式声明模型。",
                    if version == SchemaVersion::V2 {
                        "V2"
                    } else {
                        "V1"
                    }
                ),
            )
            .with_subject(id),
        );
    }

    let enabled_model_count = models.iter().filter(|m| !m.disabled).count();

    ProviderSummary {
        id: id.to_string(),
        name,
        package,
        npm,
        base_url,
        auth: auth_info.kind,
        auth_hint: auth_info.hint,
        auth_ref: auth_info.reference,
        auth_ok: auth_info.ok,
        model_count: models.len(),
        enabled_model_count,
        headers_count,
        raw_keys: obj.keys().cloned().collect(),
        models,
    }
}

fn parse_model(id: &str, value: &Value) -> ModelSummary {
    let obj = value.as_object();
    let cap = obj
        .and_then(|o| o.get("capabilities"))
        .and_then(Value::as_object);
    let limit = obj.and_then(|o| o.get("limit")).and_then(Value::as_object);
    let cost = obj.and_then(|o| o.get("cost")).and_then(Value::as_object);

    let reasoning = cap.and_then(|c| c.get("reasoning")).and_then(|v| match v {
        Value::Bool(b) => Some(*b),
        Value::Object(_) => Some(true),
        _ => None,
    });

    let input_modalities = cap
        .and_then(|c| c.get("input"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    ModelSummary {
        id: id.to_string(),
        model_id: obj
            .and_then(|o| o.get("modelID").or_else(|| o.get("id")))
            .and_then(Value::as_str)
            .map(str::to_string),
        name: obj
            .and_then(|o| o.get("name"))
            .and_then(Value::as_str)
            .map(str::to_string),
        context: limit.and_then(|l| as_u64(l.get("context"))),
        output: limit.and_then(|l| as_u64(l.get("output"))),
        input_modalities,
        tools: cap
            .and_then(|c| as_bool(c.get("tools")))
            .or_else(|| obj.and_then(|o| as_bool(o.get("tool_call")))),
        reasoning,
        temperature: cap.and_then(|c| as_bool(c.get("temperature"))),
        cost_input: cost.and_then(|c| as_f64(c.get("input"))),
        cost_output: cost.and_then(|c| as_f64(c.get("output"))),
        cost_cache_read: cost
            .and_then(|c| c.get("cache").and_then(|cache| as_f64(cache.get("read"))))
            .or_else(|| cost.and_then(|c| as_f64(c.get("cache_read")))),
        disabled: obj
            .and_then(|o| as_bool(o.get("disabled")))
            .unwrap_or(false),
        relay: obj
            .and_then(|o| o.get("__relay"))
            .and_then(|value| serde_json::from_value(value.clone()).ok()),
    }
}

struct AuthInfo {
    kind: AuthKind,
    hint: Option<String>,
    reference: Option<String>,
    ok: Option<bool>,
}

fn detect_auth(
    provider: &Map<String, Value>,
    container: Option<&Map<String, Value>>,
    container_key: &str,
) -> AuthInfo {
    let hint = if container_key.is_empty() {
        None
    } else {
        Some(format!("{container_key}.apiKey"))
    };

    if let Some(api_key) = container.and_then(|c| c.get("apiKey")) {
        let parsed = parse_auth_value(api_key);
        if parsed.kind != AuthKind::None {
            return AuthInfo {
                kind: parsed.kind,
                hint,
                reference: parsed.reference,
                ok: parsed.ok,
            };
        }
    }

    if let Some(items) = provider.get("env").and_then(Value::as_array) {
        if let Some(name) = items
            .iter()
            .filter_map(Value::as_str)
            .find(|s| !s.is_empty())
        {
            return AuthInfo {
                kind: AuthKind::EnvRef,
                hint: Some("env".to_string()),
                reference: Some(name.to_string()),
                ok: Some(env_is_set(name)),
            };
        }
    }

    let header_auth = provider
        .get("headers")
        .and_then(Value::as_object)
        .map(|headers| {
            headers.keys().any(|key| {
                let key = key.to_ascii_lowercase();
                key == "authorization" || key.contains("api-key") || key.contains("api_key")
            })
        })
        .unwrap_or(false);
    if header_auth {
        return AuthInfo {
            kind: AuthKind::Header,
            hint: Some("headers".to_string()),
            reference: None,
            ok: None,
        };
    }

    AuthInfo {
        kind: AuthKind::None,
        hint: None,
        reference: None,
        ok: None,
    }
}

fn parse_auth_value(value: &Value) -> AuthInfo {
    let none = || AuthInfo {
        kind: AuthKind::None,
        hint: None,
        reference: None,
        ok: None,
    };

    match value {
        Value::String(s) if s.starts_with("{file:") => {
            let path = s
                .strip_prefix("{file:")
                .and_then(|rest| rest.strip_suffix('}'))
                .unwrap_or_default()
                .trim()
                .to_string();
            let ok = Some(resolve_tilde(&path).is_file());
            AuthInfo {
                kind: AuthKind::FileRef,
                hint: None,
                reference: Some(path),
                ok,
            }
        }
        Value::String(s) if s.starts_with("{env:") => {
            let name = s
                .strip_prefix("{env:")
                .and_then(|rest| rest.strip_suffix('}'))
                .unwrap_or_default()
                .trim()
                .to_string();
            AuthInfo {
                kind: AuthKind::EnvRef,
                hint: None,
                reference: Some(name.clone()),
                ok: Some(env_is_set(&name)),
            }
        }
        Value::String(s) if !s.is_empty() => AuthInfo {
            kind: AuthKind::Plain,
            hint: None,
            reference: None,
            ok: Some(true),
        },
        Value::Object(map) => {
            if let Some(file) = map.get("file").and_then(Value::as_str) {
                return AuthInfo {
                    kind: AuthKind::FileRef,
                    hint: None,
                    reference: Some(file.to_string()),
                    ok: Some(resolve_tilde(file).is_file()),
                };
            }
            if let Some(name) = map.get("env").and_then(Value::as_str) {
                return AuthInfo {
                    kind: AuthKind::EnvRef,
                    hint: None,
                    reference: Some(name.to_string()),
                    ok: Some(env_is_set(name)),
                };
            }
            none()
        }
        _ => none(),
    }
}

fn env_is_set(name: &str) -> bool {
    std::env::var_os(name)
        .map(|value| !value.is_empty())
        .unwrap_or(false)
}

pub fn resolve_tilde(path: &str) -> std::path::PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    std::path::PathBuf::from(path)
}

fn as_u64(value: Option<&Value>) -> Option<u64> {
    value.and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_f64().map(|f| f as u64))
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    })
}

fn as_f64(value: Option<&Value>) -> Option<f64> {
    value.and_then(|v| {
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    })
}

fn as_bool(value: Option<&Value>) -> Option<bool> {
    value.and_then(|v| v.as_bool())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{FileFormat, Scope};

    fn file() -> ConfigFile {
        ConfigFile {
            path: "/tmp/opencode.jsonc".into(),
            scope: Scope::Global,
            exists: true,
            format: FileFormat::Jsonc,
            modified_ms: Some(0),
            size: 0,
        }
    }

    const V2: &str = r#"
    {
      // generated block
      "$schema": "https://opencode.ai/config.json",
      "model": "acme/fast",
      "providers": {
        "acme": {
          "name": "Acme",
          "package": "@opencode/ai/providers/openai-compatible",
          "settings": {
            "baseURL": "https://api.acme.test/v1",
            "apiKey": "{file:/tmp/acme.key}",
          },
          "models": {
            "fast": {
              "name": "Fast",
              "limit": { "context": 128000, "output": 8192 },
              "capabilities": {
                "tools": true,
                "reasoning": { "supported": true },
                "input": ["text", "image"],
              },
              "cost": { "input": 0.2, "output": 0.8 },
            },
            "off": { "disabled": true },
          },
        },
      },
    }
    "#;

    #[test]
    fn parses_v2_with_comments_and_trailing_commas() {
        let summary = scan_text(file(), V2);
        assert_eq!(summary.parse_error, None);
        assert_eq!(summary.schema_version, SchemaVersion::V2);
        assert_eq!(summary.default_model.as_deref(), Some("acme/fast"));
        assert_eq!(summary.stats.provider_count, 1);
        assert_eq!(summary.stats.model_count, 2);
        assert_eq!(summary.stats.enabled_model_count, 1);
        assert_eq!(summary.stats.disabled_model_count, 1);

        let provider = &summary.providers[0];
        assert_eq!(provider.id, "acme");
        assert_eq!(provider.auth, AuthKind::FileRef);
        assert_eq!(provider.auth_hint.as_deref(), Some("settings.apiKey"));
        assert_eq!(
            provider.base_url.as_deref(),
            Some("https://api.acme.test/v1")
        );

        let fast = provider.models.iter().find(|m| m.id == "fast").unwrap();
        assert_eq!(fast.context, Some(128_000));
        assert_eq!(fast.output, Some(8_192));
        assert_eq!(fast.tools, Some(true));
        assert_eq!(fast.reasoning, Some(true));
        assert_eq!(fast.input_modalities, vec!["text", "image"]);
        assert_eq!(fast.cost_input, Some(0.2));
    }

    #[test]
    fn never_serializes_plaintext_keys() {
        let text = r#"{
          "provider": {
            "x": {
              "npm": "@ai-sdk/openai-compatible",
              "options": {
                "baseURL": "https://x.test/v1",
                "apiKey": "sk-super-secret-value"
              },
              "models": { "m": { "name": "M" } }
            }
          }
        }"#;
        let summary = scan_text(file(), text);
        assert_eq!(summary.schema_version, SchemaVersion::V1);
        assert_eq!(summary.providers[0].auth, AuthKind::Plain);
        let json = serde_json::to_string(&summary).unwrap();
        assert!(!json.contains("sk-super-secret-value"));
        assert!(!json.contains("super-secret"));
        assert!(summary.warnings.iter().any(|w| w.code == "plaintext-key"));
    }

    #[test]
    fn reports_parse_errors_without_panicking() {
        let summary = scan_text(file(), "{ \"providers\": ");
        assert!(summary.parse_error.is_some());
        assert_eq!(summary.providers.len(), 0);
    }

    #[test]
    fn handles_missing_providers() {
        let summary = scan_text(file(), r#"{ "$schema": "x", "model": "a/b" }"#);
        assert_eq!(summary.schema_version, SchemaVersion::Unknown);
        assert_eq!(summary.default_model.as_deref(), Some("a/b"));
        assert!(summary.warnings.iter().any(|w| w.code == "no-providers"));
    }
}

