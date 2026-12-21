//! Safe import/export of OpenCode JSONC configuration files.
//!
//! Exports preserve comments and formatting while redacting literal credentials.
//! Imports are previewed first and replace one existing target config only;
//! callers must provide the hashes observed during preview to prevent stale writes.

use crate::store::{sha256_hex, write_bytes};
use crate::types::SchemaVersion;
use crate::writeback::{create_snapshot, write_atomic_preserve};
use jsonc_parser::ast::Value as AstValue;
use jsonc_parser::{parse_to_ast, parse_to_serde_value, CollectOptions, ParseOptions};
use serde::Serialize;
use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_CONFIG_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigImportPreview {
    pub source_path: String,
    pub source_hash: String,
    pub source_bytes: u64,
    pub source_version: SchemaVersion,
    pub provider_count: usize,
    pub model_count: usize,
    pub has_inline_secrets: bool,
    pub inline_secret_count: usize,
    pub target_path: String,
    pub target_hash: String,
    pub target_version: SchemaVersion,
    pub target_bytes: u64,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigImportResult {
    pub source_path: String,
    pub target_path: String,
    pub snapshot_id: String,
    pub imported_hash: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigImportAssessment {
    pub preview: ConfigImportPreview,
    pub schema_report: crate::schema::SchemaReport,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigExportResult {
    pub source_path: String,
    pub output_path: String,
    pub source_hash: String,
    pub output_hash: String,
    pub bytes: u64,
    pub redacted_secrets: usize,
}

struct ParsedConfig {
    version: SchemaVersion,
    provider_count: usize,
    model_count: usize,
}

fn read_limited(path: &Path) -> Result<Vec<u8>, String> {
    let metadata = std::fs::metadata(path).map_err(|err| format!("读取文件信息失败：{err}"))?;
    if !metadata.is_file() {
        return Err("配置路径不是普通文件".into());
    }
    if metadata.len() > MAX_CONFIG_BYTES {
        return Err(format!(
            "配置文件超过 {} MB，已拒绝处理",
            MAX_CONFIG_BYTES / 1024 / 1024
        ));
    }
    let file = std::fs::File::open(path).map_err(|err| format!("打开配置失败：{err}"))?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| format!("读取配置失败：{err}"))?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(format!(
            "配置文件超过 {} MB，已拒绝处理",
            MAX_CONFIG_BYTES / 1024 / 1024
        ));
    }
    Ok(bytes)
}

fn parse_config(text: &str) -> Result<ParsedConfig, String> {
    let value: Value = parse_to_serde_value(text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let root = value.as_object().ok_or("配置根节点必须是 JSON 对象")?;
    let has_v1 = root.contains_key("provider");
    let has_v2 = root.contains_key("providers");
    let version = match (has_v1, has_v2) {
        (true, false) => SchemaVersion::V1,
        (false, true) => SchemaVersion::V2,
        (true, true) => return Err("配置同时包含 provider 和 providers，无法确定格式版本".into()),
        (false, false) => return Err("配置中找不到 provider/providers 厂商区块".into()),
    };
    let (provider_count, model_count) = {
        let providers = root
            .get(if version == SchemaVersion::V1 {
                "provider"
            } else {
                "providers"
            })
            .and_then(Value::as_object)
            .ok_or("provider/providers 必须是 JSON 对象")?;
        let model_count = providers
            .values()
            .filter_map(|provider| provider.get("models").and_then(Value::as_object))
            .map(serde_json::Map::len)
            .sum();
        (providers.len(), model_count)
    };
    Ok(ParsedConfig {
        version,
        provider_count,
        model_count,
    })
}

fn sensitive_key(name: &str) -> bool {
    let normalized: String = name
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    matches!(
        normalized.as_str(),
        "apikey"
            | "token"
            | "accesstoken"
            | "secret"
            | "clientsecret"
            | "password"
            | "authorization"
            | "accesskey"
            | "secretaccesskey"
            | "privatekey"
            | "credential"
            | "xapikey"
    ) || normalized.ends_with("apikey")
        || normalized.ends_with("accesstoken")
        || normalized.ends_with("clientsecret")
        || normalized.ends_with("secretaccesskey")
        || normalized.ends_with("credential")
}

fn is_reference(value: &str) -> bool {
    let value = value.trim();
    value.starts_with("{file:")
        || value.starts_with("{env:")
        || (value.starts_with("${") && value.ends_with('}'))
        || value
            .strip_prefix('$')
            .map(|name| {
                !name.is_empty()
                    && name
                        .chars()
                        .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_')
            })
            .unwrap_or(false)
}

fn collect_secret_ranges(value: &AstValue<'_>, ranges: &mut Vec<std::ops::Range<usize>>) {
    match value {
        AstValue::Object(object) => {
            for property in &object.properties {
                if sensitive_key(property.name.as_str()) {
                    if let AstValue::StringLit(literal) = &property.value {
                        if !literal.value.trim().is_empty() && !is_reference(&literal.value) {
                            ranges.push(literal.range.start..literal.range.end);
                        }
                    }
                }
                collect_secret_ranges(&property.value, ranges);
            }
        }
        AstValue::Array(array) => {
            for value in &array.elements {
                collect_secret_ranges(value, ranges);
            }
        }
        _ => {}
    }
}

fn redacted_config(text: &str) -> Result<(String, usize), String> {
    let parsed = parse_to_ast(text, &CollectOptions::default(), &ParseOptions::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let root = parsed.value.ok_or("配置文件为空")?;
    let mut ranges = Vec::new();
    collect_secret_ranges(&root, &mut ranges);
    ranges.sort_by_key(|range| std::cmp::Reverse(range.start));
    let count = ranges.len();
    let mut output = text.to_string();
    for range in ranges {
        output.replace_range(range, "\"\"");
    }
    parse_to_serde_value::<Value>(&output, &Default::default())
        .map_err(|err| format!("脱敏后 JSONC 校验失败：{err}"))?;
    Ok((output, count))
}

fn canonical(path: &Path) -> Result<PathBuf, String> {
    std::fs::canonicalize(path).map_err(|err| format!("解析文件路径失败：{err}"))
}

fn validate_target_format(text: &str, target_path: &Path) -> Result<(), String> {
    if target_path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
    {
        serde_json::from_str::<Value>(text).map_err(|_| {
            "目标文件是 .json；导入源必须是严格 JSON，不能含 JSONC 注释或尾随逗号。".to_string()
        })?;
    }
    Ok(())
}

/// Read and validate a source config, then prepare a replacement preview for an
/// existing target config. No files are modified.
pub fn preview_config_import(
    source_path: &Path,
    target_path: &Path,
) -> Result<ConfigImportPreview, String> {
    if canonical(source_path)? == canonical(target_path)? {
        return Err("导入源与目标配置不能是同一个文件".into());
    }
    let source_bytes = read_limited(source_path)?;
    let target_bytes = read_limited(target_path)?;
    let source_text =
        std::str::from_utf8(&source_bytes).map_err(|_| "导入文件不是 UTF-8 文本".to_string())?;
    let target_text =
        std::str::from_utf8(&target_bytes).map_err(|_| "目标配置不是 UTF-8 文本".to_string())?;
    let source = parse_config(source_text)?;
    let target = parse_config(target_text)?;
    validate_target_format(source_text, target_path)?;
    let mut ranges = Vec::new();
    let ast = parse_to_ast(
        source_text,
        &CollectOptions::default(),
        &ParseOptions::default(),
    )
    .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    if let Some(root) = ast.value {
        collect_secret_ranges(&root, &mut ranges);
    }
    let inline_secret_count = ranges.len();
    let mut warnings = vec![
        "应用后会整体替换目标文件；目标文件会先创建快照。".to_string(),
        "导入源与目标必须使用相同的 V1/V2 格式；跨版本转换请先在配置诊断中单独迁移。".to_string(),
    ];
    if inline_secret_count > 0 {
        warnings.push(format!(
            "导入源包含 {inline_secret_count} 个明文凭证字段；为避免把密钥写入配置文件，必须先将其替换为 file/env 引用或清空。"
        ));
    }
    if source.version != target.version {
        warnings.push("源文件与目标文件格式版本不同，当前不能直接导入。".to_string());
    }
    Ok(ConfigImportPreview {
        source_path: source_path.to_string_lossy().to_string(),
        source_hash: sha256_hex(&source_bytes),
        source_bytes: source_bytes.len() as u64,
        source_version: source.version,
        provider_count: source.provider_count,
        model_count: source.model_count,
        has_inline_secrets: inline_secret_count > 0,
        inline_secret_count,
        target_path: target_path.to_string_lossy().to_string(),
        target_hash: sha256_hex(&target_bytes),
        target_version: target.version,
        target_bytes: target_bytes.len() as u64,
        warnings,
    })
}

/// Replace the entire target config after checking the exact source and target
/// hashes shown in the preview. JSONC text is preserved byte-for-byte.
pub fn apply_config_import(
    source_path: &Path,
    target_path: &Path,
    expected_source_hash: &str,
    expected_target_hash: &str,
) -> Result<ConfigImportResult, String> {
    let preview = preview_config_import(source_path, target_path)?;
    if preview.source_hash != expected_source_hash {
        return Err("导入源文件在预览后已变化，请重新预览。".into());
    }
    if preview.target_hash != expected_target_hash {
        return Err("目标配置在预览后已变化，请重新预览。".into());
    }
    if preview.source_version != preview.target_version {
        return Err("源文件与目标文件格式版本不同，请先完成 V1/V2 转换。".into());
    }
    if preview.has_inline_secrets {
        return Err(
            "导入文件含明文密钥。请先将密钥改为 Relay file 引用、环境变量引用，或清空后再导入。"
                .into(),
        );
    }
    let bytes = read_limited(source_path)?;
    let before = read_limited(target_path)?;
    let source_hash = sha256_hex(&bytes);
    let target_hash = sha256_hex(&before);
    if source_hash != expected_source_hash || target_hash != expected_target_hash {
        return Err("源文件或目标配置在导入期间发生变化，请重新预览。".into());
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| "导入文件不是 UTF-8 文本".to_string())?;
    parse_config(text)?;
    validate_target_format(text, target_path)?;

    let snapshot_id = create_snapshot(target_path, "import-config", None)?;
    let target_before_write = read_limited(target_path)?;
    if sha256_hex(&target_before_write) != expected_target_hash {
        return Err("目标配置在创建快照后又发生变化；未写入导入文件，请重新预览。".into());
    }
    if let Err(error) = write_atomic_preserve(target_path, &bytes) {
        return Err(format!("写入导入配置失败，原配置未改变：{error}"));
    }
    let written = match read_limited(target_path) {
        Ok(written) => written,
        Err(error) => {
            let rollback = write_atomic_preserve(target_path, &before);
            return match rollback {
                Ok(()) => Err(format!("写后读取校验失败，已自动恢复原配置：{error}")),
                Err(rollback_error) => Err(format!(
                    "写后读取校验失败，自动回滚也失败：{rollback_error}。原配置快照：{snapshot_id}"
                )),
            };
        }
    };
    let valid = sha256_hex(&written) == source_hash
        && std::str::from_utf8(&written)
            .ok()
            .and_then(|text| parse_config(text).ok())
            .is_some();
    if !valid {
        let rollback = write_atomic_preserve(target_path, &before);
        return match rollback {
            Ok(()) => Err("导入后校验失败，已自动恢复原配置。".into()),
            Err(error) => Err(format!(
                "导入后校验失败，自动回滚也失败：{error}。原配置快照：{snapshot_id}"
            )),
        };
    }
    Ok(ConfigImportResult {
        source_path: source_path.to_string_lossy().to_string(),
        target_path: target_path.to_string_lossy().to_string(),
        snapshot_id,
        imported_hash: source_hash,
        bytes: written.len() as u64,
    })
}

/// Export the source JSONC without altering its comments/formatting. Literal
/// credentials are redacted by default; file/env references are retained.
pub fn export_config_redacted(
    source_path: &Path,
    output_path: &Path,
) -> Result<ConfigExportResult, String> {
    if canonical(source_path).ok() == canonical(output_path).ok() {
        return Err("导出目标不能覆盖当前配置文件".into());
    }
    let source_bytes = read_limited(source_path)?;
    let source_text =
        std::str::from_utf8(&source_bytes).map_err(|_| "配置不是 UTF-8 文本".to_string())?;
    parse_config(source_text)?;
    let (output, redacted_secrets) = redacted_config(source_text)?;
    write_bytes(output_path, output.as_bytes())?;
    Ok(ConfigExportResult {
        source_path: source_path.to_string_lossy().to_string(),
        output_path: output_path.to_string_lossy().to_string(),
        source_hash: sha256_hex(&source_bytes),
        output_hash: sha256_hex(output.as_bytes()),
        bytes: output.len() as u64,
        redacted_secrets,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp(text: &str) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(text.as_bytes()).unwrap();
        file
    }

    const V2: &str = r#"{
  // keep this comment
  "$schema": "https://opencode.ai/config.json",
  "providers": {
    "acme": {
      "name": "Acme",
      "settings": { "apiKey": "sk-secret", "baseURL": "https://example.test/v1" },
      "models": { "fast": { "disabled": false, "name": "Fast" } }
    }
  }
}"#;

    #[test]
    fn redacts_literal_secrets_but_keeps_references_and_jsonc() {
        let text = r#"{
  // preserve comment
  "providers": { "x": { "settings": {
    "apiKey": "sk-secret",
    "Authorization": "Bearer secret-token",
    "credential": "provider-secret",
    "password": "{file:~/.config/relay/keys/x.key}",
    "token": "{env:API_TOKEN}",
    "accessToken": "$OPENROUTER_API_KEY",
    "clientSecret": "$literal-secret"
  }, "models": {} } }
}"#;
        let (redacted, count) = redacted_config(text).unwrap();
        assert_eq!(count, 4);
        assert!(redacted.contains("// preserve comment"));
        assert!(redacted.contains("\"apiKey\": \"\""));
        assert!(redacted.contains("\"Authorization\": \"\""));
        assert!(redacted.contains("\"credential\": \"\""));
        assert!(redacted.contains("{file:~/.config/relay/keys/x.key}"));
        assert!(redacted.contains("{env:API_TOKEN}"));
        assert!(redacted.contains("$OPENROUTER_API_KEY"));
        assert!(redacted.contains("\"clientSecret\": \"\""));
        parse_to_serde_value::<Value>(&redacted, &Default::default()).unwrap();
    }

    #[test]
    fn import_preview_detects_version_and_plaintext_secrets() {
        let source = temp(V2);
        let target = temp(&V2.replace("Acme", "Old"));
        let preview = preview_config_import(source.path(), target.path()).unwrap();
        assert_eq!(preview.provider_count, 1);
        assert_eq!(preview.model_count, 1);
        assert!(preview.has_inline_secrets);

        let v1 = temp(r#"{ "provider": {} }"#);
        let mismatch = preview_config_import(v1.path(), target.path()).unwrap();
        assert_ne!(mismatch.source_version, mismatch.target_version);
        assert!(mismatch
            .warnings
            .iter()
            .any(|warning| warning.contains("版本")));
    }

    #[test]
    fn export_is_redacted_and_keeps_formatting() {
        let source = temp(V2);
        let output = tempfile::NamedTempFile::new().unwrap();
        let result = export_config_redacted(source.path(), output.path()).unwrap();
        let text = std::fs::read_to_string(output.path()).unwrap();
        assert_eq!(result.redacted_secrets, 1);
        assert!(text.contains("// keep this comment"));
        assert!(!text.contains("sk-secret"));
    }

    #[test]
    fn apply_import_replaces_only_after_hash_checks() {
        let source = temp(
            r#"{
  "$schema": "https://opencode.ai/config.json",
  "providers": { "new": { "name": "New", "models": {} } }
}"#,
        );
        let target = temp(
            r#"{
  "$schema": "https://opencode.ai/config.json",
  "providers": { "old": { "name": "Old", "models": {} } }
}"#,
        );
        let preview = preview_config_import(source.path(), target.path()).unwrap();
        let result = apply_config_import(
            source.path(),
            target.path(),
            &preview.source_hash,
            &preview.target_hash,
        )
        .unwrap();
        assert!(result.bytes > 0);
        let imported = std::fs::read_to_string(target.path()).unwrap();
        assert!(imported.contains("\"new\""));
        assert!(!imported.contains("\"old\""));

        let stale = preview_config_import(source.path(), target.path()).unwrap();
        std::fs::write(target.path(), r#"{ "providers": {} }"#).unwrap();
        let before = std::fs::read(target.path()).unwrap();
        let error = apply_config_import(
            source.path(),
            target.path(),
            &stale.source_hash,
            &stale.target_hash,
        )
        .unwrap_err();
        assert!(error.contains("目标配置"));
        assert_eq!(std::fs::read(target.path()).unwrap(), before);
    }

    #[test]
    fn apply_import_rejects_plaintext_credentials_without_touching_target() {
        let source = temp(V2);
        let target = temp(&V2.replace("Acme", "Old"));
        let before = std::fs::read(target.path()).unwrap();
        let preview = preview_config_import(source.path(), target.path()).unwrap();
        let error = apply_config_import(
            source.path(),
            target.path(),
            &preview.source_hash,
            &preview.target_hash,
        )
        .unwrap_err();
        assert!(error.contains("明文密钥"));
        assert_eq!(std::fs::read(target.path()).unwrap(), before);
    }
}
