use crate::chains::Chain;
use crate::pipeline::Pipeline;
use crate::settings::load_settings;
use crate::store::{data_dir, now_millis, now_secs, sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use similar::TextDiff;
use std::io::Write;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WritePreview {
    pub path: String,
    pub before_hash: String,
    pub diff: String,
    pub changed: bool,
    pub warnings: Vec<String>,
    pub before_model: Option<String>,
    pub after_model: Option<String>,
    pub selected: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteResult {
    pub path: String,
    pub snapshot_id: String,
    pub after_hash: String,
    pub changed: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotMeta {
    pub id: String,
    pub path: String,
    pub created_at: u64,
    pub hash: String,
    pub bytes: u64,
    pub reason: String,
    pub pipeline: Option<String>,
}

pub fn snapshots_dir() -> PathBuf {
    data_dir().join("snapshots")
}

pub fn preview(path: &Path, pipeline: &Pipeline) -> Result<WritePreview, String> {
    let bytes = std::fs::read(path).map_err(|err| format!("读取配置失败：{err}"))?;
    let before_hash = sha256_hex(&bytes);
    let text = String::from_utf8(bytes).map_err(|_| "配置不是 UTF-8 文本".to_string())?;
    let (after, warnings) = generate(&text, pipeline)?;
    let before_model = root_string(&text, "model");
    let after_model = pipeline.primary.clone();
    let changed = text != after;
    let diff = if changed {
        unified_diff(&text, &after, path)
    } else {
        String::new()
    };
    Ok(WritePreview {
        path: path.to_string_lossy().to_string(),
        before_hash,
        diff,
        changed,
        warnings,
        before_model,
        after_model,
        selected: pipeline.order(),
    })
}

pub fn apply(
    path: &Path,
    pipeline: &Pipeline,
    expected_hash: Option<&str>,
) -> Result<WriteResult, String> {
    let before_bytes = std::fs::read(path).map_err(|err| format!("读取配置失败：{err}"))?;
    let before_hash = sha256_hex(&before_bytes);
    if let Some(expected) = expected_hash {
        if !expected.is_empty() && expected != before_hash {
            return Err("配置文件已被外部修改；请重新预览后再应用。".into());
        }
    }
    let before =
        String::from_utf8(before_bytes.clone()).map_err(|_| "配置不是 UTF-8 文本".to_string())?;
    let (after, warnings) = generate(&before, pipeline)?;
    if after == before {
        return Ok(WriteResult {
            path: path.to_string_lossy().to_string(),
            snapshot_id: String::new(),
            after_hash: before_hash,
            changed: false,
            warnings,
        });
    }

    let snapshot = create_snapshot(path, "writeback", Some(&pipeline.id))?;
    write_atomic_preserve(path, after.as_bytes())?;

    if let Err(err) = verify(&after, pipeline) {
        let _ = write_atomic_preserve(path, &before_bytes);
        return Err(format!("写后校验失败，已自动回滚：{err}"));
    }

    Ok(WriteResult {
        path: path.to_string_lossy().to_string(),
        snapshot_id: snapshot,
        after_hash: sha256_hex(after.as_bytes()),
        changed: true,
        warnings,
    })
}

fn verify(text: &str, pipeline: &Pipeline) -> Result<(), String> {
    let root: Value = jsonc_parser::parse_to_serde_value(text, &Default::default())
        .map_err(|err| format!("写后 JSONC 解析失败：{err}"))?;
    let model = root
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if let Some(primary) = &pipeline.primary {
        if model != primary {
            return Err(format!("model 字段为 `{model}`，期望 `{primary}`"));
        }
    }
    let providers = root
        .get("providers")
        .or_else(|| root.get("provider"))
        .and_then(Value::as_object)
        .ok_or("写后找不到 providers/provider 对象")?;
    for key in pipeline.order() {
        let (provider, model) = split_ref(&key)?;
        let entry = providers
            .get(provider)
            .and_then(|p| p.get("models"))
            .and_then(|m| m.get(model))
            .ok_or_else(|| format!("写后找不到模型 `{key}`"))?;
        if entry
            .get("disabled")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Err(format!("模型 `{key}` 仍处于 disabled"));
        }
    }
    Ok(())
}

/// Produce the new config text.
fn generate(text: &str, pipeline: &Pipeline) -> Result<(String, Vec<String>), String> {
    let selected = pipeline.order();
    if selected.is_empty() {
        return Err("策略没有主模型".into());
    }
    let root: Value = jsonc_parser::parse_to_serde_value(text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;

    let mut warnings = Vec::new();
    validate_selection(&root, &selected)?;

    let mut replacements: Vec<(Range<usize>, String)> = Vec::new();

    // 1. root model
    let primary = pipeline.primary.clone().ok_or("策略没有主模型")?;
    set_top_string(&mut replacements, text, "model", &primary)?;

    // 2. optional small_model field, if it already exists
    if let Some(small) = pipeline
        .roles
        .get("small")
        .or_else(|| pipeline.roles.get("small_model"))
    {
        if find_top_value_span(text, "small_model").is_some() {
            set_top_string(&mut replacements, text, "small_model", small)?;
        } else {
            warnings.push("配置没有 `small_model` 字段；small 角色未写回。".into());
        }
    }

    // 3. enable selected models in place (V1 `provider` or V2 `providers`)
    let provider_key = if root.get("providers").is_some() {
        "providers"
    } else if root.get("provider").is_some() {
        "provider"
    } else {
        ""
    };
    if !provider_key.is_empty() {
        if let Some(providers_span) = find_top_value_span(text, provider_key) {
            for key in &selected {
                if let Some(span) = disabled_true_span(text, &providers_span, key) {
                    replacements.push((span, "false".into()));
                }
            }
        } else {
            warnings.push(format!(
                "配置里找不到 `{provider_key}` 对象；未启用选中模型。"
            ));
        }
    } else {
        warnings.push("配置里没有 `providers` / `provider`；只更新 model 字段。".into());
    }

    if !pipeline.roles.is_empty() {
        warnings.push("roles / agent 映射暂不写回（M3 后续）。".into());
    }

    let after = apply_replacements(text, replacements);
    Ok((after, warnings))
}

fn validate_selection(root: &Value, keys: &[String]) -> Result<(), String> {
    let providers = root
        .get("providers")
        .or_else(|| root.get("provider"))
        .and_then(Value::as_object)
        .ok_or("配置中没有 providers 或 provider")?;
    let mut missing = Vec::new();
    for key in keys {
        let (provider, model) = split_ref(key)?;
        let found = providers
            .get(provider)
            .and_then(|entry| entry.get("models"))
            .and_then(|models| models.get(model))
            .is_some();
        if !found {
            missing.push(key.clone());
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!("以下模型不在配置中：{}", missing.join(", ")))
    }
}

// ---------- proxy chains → config provider ----------

/// Strip `//` line comments so emptiness checks ignore them.
fn strip_comments(text: &str) -> String {
    text.lines()
        .map(|line| match line.find("//") {
            Some(index) => &line[..index],
            None => line,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Render a JSON value: member lines get `indent + "  "`, closing lines get
/// `indent` so the block aligns with its siblings.
fn render_indented(value: &Value, indent: &str) -> String {
    let pretty = serde_json::to_string_pretty(value).unwrap_or_else(|_| "null".into());
    let lines: Vec<&str> = pretty.lines().collect();
    let mut out = String::new();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            out.push('\n');
            if index + 1 == lines.len() {
                out.push_str(indent);
            } else {
                out.push_str(indent);
                out.push_str("  ");
            }
        }
        out.push_str(line);
    }
    out
}

/// OpenCode accepts two provider field shapes: `package` + `settings`
/// (`@opencode/ai/providers/*`, used by the configs Relay manages) and
/// `npm` + `options` (raw AI SDK packages). Mirror whatever the existing
/// providers use so OpenCode can resolve the package.
fn uses_package_fields(root: &Value) -> bool {
    if root.get("provider").is_some() && root.get("providers").is_none() {
        return true;
    }
    let Some(providers) = root
        .get("providers")
        .or_else(|| root.get("provider"))
        .and_then(Value::as_object)
    else {
        return true;
    };
    for (id, entry) in providers {
        if id == "relay" {
            continue;
        }
        let Some(object) = entry.as_object() else {
            continue;
        };
        if object.contains_key("package") || object.contains_key("settings") {
            return true;
        }
        if object.contains_key("npm") || object.contains_key("options") {
            return false;
        }
    }
    // Default to the shape Relay writes elsewhere in the app.
    true
}

/// Build the `relay` provider payload exposing every chain as a model.
fn relay_provider(chains: &[Chain], base_url: &str, api_key: &str, package_fields: bool) -> Value {
    let mut models = Map::new();
    for chain in chains {
        let mut entry = Map::new();
        entry.insert("name".into(), Value::String(chain.name.clone()));
        entry.insert("disabled".into(), Value::Bool(false));
        if let Some(description) = &chain.description {
            entry.insert("description".into(), Value::String(description.clone()));
        }
        models.insert(chain.id.clone(), Value::Object(entry));
    }
    if package_fields {
        json!({
            "name": "Relay 代理链路",
            "package": "@opencode/ai/providers/openai-compatible",
            "settings": { "baseURL": base_url, "apiKey": api_key },
            "models": Value::Object(models),
        })
    } else {
        json!({
            "name": "Relay 代理链路",
            "npm": "@ai-sdk/openai-compatible",
            "options": { "baseURL": base_url, "apiKey": api_key },
            "models": Value::Object(models),
        })
    }
}

/// Insert `key: value` into the object at `object` (span covers the braces),
/// attaching the comma right after the previous entry instead of before the
/// closing brace.
fn insert_into_object(
    text: &str,
    object: &Range<usize>,
    key: &str,
    value: &Value,
    indent: &str,
) -> String {
    let mut out = text.to_string();
    let inner_start = object.start + 1;
    let inner_end = object.end.saturating_sub(1);
    let inner = text.get(inner_start..inner_end).unwrap_or("");
    let has_entries = !strip_comments(inner).trim().is_empty();
    let mut insert_at = inner_end;
    while insert_at > inner_start && text.as_bytes()[insert_at - 1].is_ascii_whitespace() {
        insert_at -= 1;
    }
    let rendered = render_indented(value, indent);
    // No trailing newline: whatever whitespace already precedes the closing
    // brace stays intact (or the brace follows on the same line for compact
    // `}}` styles).
    let piece = if has_entries {
        format!(",\n{indent}\"{key}\": {rendered}")
    } else {
        format!("\n{indent}\"{key}\": {rendered}")
    };
    out.replace_range(insert_at..insert_at, &piece);
    out
}

/// Write the relay provider (one model per chain) plus the active chain as the
/// top-level `model`, preserving the rest of the JSONC file.
fn generate_chains(
    text: &str,
    chains: &[Chain],
    active: &str,
    base_url: &str,
    api_key: &str,
) -> Result<(String, Vec<String>), String> {
    if chains.is_empty() {
        return Err("没有可写回的链路（链路不能为空）".into());
    }
    if !chains.iter().any(|chain| chain.id == active) {
        return Err(format!("找不到链路 `{active}`"));
    }
    let root: Value = jsonc_parser::parse_to_serde_value(text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let package_fields = uses_package_fields(&root);
    let provider = relay_provider(chains, base_url, api_key, package_fields);
    let provider_key = if root.get("provider").is_some() && root.get("providers").is_none() {
        "provider"
    } else {
        "providers"
    };

    let mut warnings = Vec::new();
    let mut after = text.to_string();
    match find_top_value_span(&after, provider_key) {
        Some(span) => {
            if let Some(existing) = find_in_object(&after, &span, "relay") {
                let rendered = render_indented(&provider, "");
                after.replace_range(existing, &rendered);
            } else {
                after = insert_into_object(&after, &span, "relay", &provider, "    ");
            }
        }
        None => {
            let Some(root_span) = root_object_span(&after) else {
                return Err("配置根节点不是对象".into());
            };
            let block = json!({ provider_key: { "relay": provider } });
            after =
                insert_into_object(&after, &root_span, provider_key, &block[provider_key], "  ");
            warnings.push(format!(
                "配置里原本没有 `{provider_key}`；已新增并写入 relay 链路。"
            ));
        }
    }

    // Top-level default model → relay/<active chain>
    let model_ref = format!("relay/{active}");
    if find_top_value_span(&after, "model").is_some() {
        let span = find_top_value_span(&after, "model").unwrap();
        after.replace_range(span, &format!("\"{model_ref}\""));
    } else if let Some(root_span) = root_object_span(&after) {
        after = insert_into_object(&after, &root_span, "model", &Value::String(model_ref), "  ");
    }

    let reparsed: Value = jsonc_parser::parse_to_serde_value(&after, &Default::default())
        .map_err(|err| format!("写入后解析失败：{err}"))?;
    if reparsed
        .get(provider_key)
        .and_then(|value| value.get("relay"))
        .is_none()
    {
        return Err("写入后校验失败：没有找到 relay provider".into());
    }
    Ok((after, warnings))
}

/// Span of the root `{ ... }` object.
fn root_object_span(text: &str) -> Option<Range<usize>> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end <= start {
        return None;
    }
    Some(start..end + 1)
}

pub fn preview_chains(
    path: &Path,
    chains: &[Chain],
    active: &str,
    base_url: &str,
    api_key: &str,
) -> Result<WritePreview, String> {
    let bytes = std::fs::read(path).map_err(|err| format!("读取配置失败：{err}"))?;
    let before_hash = sha256_hex(&bytes);
    let text = String::from_utf8(bytes).map_err(|_| "配置不是 UTF-8 文本".to_string())?;
    let (after, warnings) = generate_chains(&text, chains, active, base_url, api_key)?;
    let before_model = root_string(&text, "model");
    let after_model = Some(format!("relay/{active}"));
    let changed = text != after;
    let diff = if changed {
        unified_diff(&text, &after, path)
    } else {
        String::new()
    };
    Ok(WritePreview {
        path: path.to_string_lossy().to_string(),
        before_hash,
        diff,
        changed,
        warnings,
        before_model,
        after_model,
        selected: chains
            .iter()
            .find(|chain| chain.id == active)
            .map(|chain| chain.steps.clone())
            .unwrap_or_default(),
    })
}

pub fn apply_chains(
    path: &Path,
    chains: &[Chain],
    active: &str,
    base_url: &str,
    api_key: &str,
    expected_hash: Option<&str>,
) -> Result<WriteResult, String> {
    let before_bytes = std::fs::read(path).map_err(|err| format!("读取配置失败：{err}"))?;
    let before_hash = sha256_hex(&before_bytes);
    if let Some(expected) = expected_hash {
        if !expected.is_empty() && expected != before_hash {
            return Err("配置文件已被外部修改；请重新预览后再应用。".into());
        }
    }
    let before = String::from_utf8(before_bytes).map_err(|_| "配置不是 UTF-8 文本".to_string())?;
    let (after, warnings) = generate_chains(&before, chains, active, base_url, api_key)?;
    if after == before {
        return Ok(WriteResult {
            path: path.to_string_lossy().to_string(),
            snapshot_id: String::new(),
            after_hash: before_hash,
            changed: false,
            warnings,
        });
    }
    let snapshot = create_snapshot(path, "chain-write", Some(active))?;
    {
        let mut file = std::fs::File::create(path).map_err(|err| format!("写入配置失败：{err}"))?;
        file.write_all(after.as_bytes())
            .map_err(|err| format!("写入配置失败：{err}"))?;
    }
    std::thread::sleep(Duration::from_millis(10));
    Ok(WriteResult {
        path: path.to_string_lossy().to_string(),
        snapshot_id: snapshot,
        after_hash: sha256_hex(after.as_bytes()),
        changed: true,
        warnings,
    })
}

fn split_ref(key: &str) -> Result<(&str, &str), String> {
    let (provider, model) = key
        .split_once('/')
        .ok_or_else(|| format!("模型引用必须是 provider/model：{key}"))?;
    if provider.is_empty() || model.is_empty() {
        return Err(format!("模型引用不完整：{key}"));
    }
    Ok((provider, model))
}

fn find_in_object(text: &str, object: &Range<usize>, key: &str) -> Option<Range<usize>> {
    let sub = text.get(object.clone())?;
    let rel = find_top_value_span(sub, key)?;
    Some((object.start + rel.start)..(object.start + rel.end))
}

fn disabled_true_span(
    text: &str,
    providers_span: &Range<usize>,
    key: &str,
) -> Option<Range<usize>> {
    let (provider, model) = split_ref(key).ok()?;
    let provider_span = find_in_object(text, providers_span, provider)?;
    let models_span = find_in_object(text, &provider_span, "models")?;
    let model_span = find_in_object(text, &models_span, model)?;
    let disabled = find_in_object(text, &model_span, "disabled")?;
    if text.get(disabled.clone())?.trim() == "true" {
        Some(disabled)
    } else {
        None
    }
}

fn set_top_string(
    replacements: &mut Vec<(Range<usize>, String)>,
    text: &str,
    key: &str,
    value: &str,
) -> Result<(), String> {
    let span =
        find_top_value_span(text, key).ok_or_else(|| format!("配置里没有顶层字段 `{key}`"))?;
    let encoded = serde_json::to_string(value).map_err(|err| format!("编码失败：{err}"))?;
    replacements.push((span, encoded));
    Ok(())
}

fn apply_replacements(text: &str, mut spans: Vec<(Range<usize>, String)>) -> String {
    spans.sort_by_key(|item| std::cmp::Reverse(item.0.start));
    let mut out = text.to_string();
    for (range, replacement) in spans {
        out.replace_range(range, &replacement);
    }
    out
}

/// Find a top-level key's value span, skipping comments and strings.
pub(crate) fn find_top_value_span(text: &str, key: &str) -> Option<Range<usize>> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut stack: Vec<u8> = Vec::new();
    let mut last_significant: Option<u8> = None;

    while i < bytes.len() {
        match bytes[i] {
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
            b'"' => {
                let end = string_end(text, i)?;
                if stack == [b'{'] && matches!(last_significant, Some(b'{') | Some(b',')) {
                    let raw = &text[i..end];
                    if let Ok(decoded) = serde_json::from_str::<String>(raw) {
                        if decoded == key {
                            let mut j = end;
                            skip_ws(bytes, &mut j);
                            if bytes.get(j) == Some(&b':') {
                                j += 1;
                                skip_ws(bytes, &mut j);
                                let value_end = value_end(text, j)?;
                                return Some(j..value_end);
                            }
                        }
                    }
                }
                i = end;
                last_significant = Some(b'"');
                continue;
            }
            b'{' | b'[' => {
                stack.push(bytes[i]);
                last_significant = Some(bytes[i]);
            }
            b'}' | b']' => {
                stack.pop();
                last_significant = Some(bytes[i]);
            }
            b',' => last_significant = Some(b','),
            b':' => last_significant = Some(b':'),
            byte if byte.is_ascii_whitespace() => {}
            byte => last_significant = Some(byte),
        }
        i += 1;
    }
    None
}

fn value_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if start >= bytes.len() {
        return None;
    }
    match bytes[start] {
        b'"' => string_end(text, start),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut i = start;
            while i < bytes.len() {
                match bytes[i] {
                    b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                        i += 2;
                        while i < bytes.len() && bytes[i] != b'\n' {
                            i += 1;
                        }
                        continue;
                    }
                    b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                        i += 2;
                        while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                            i += 1;
                        }
                        i = (i + 2).min(bytes.len());
                        continue;
                    }
                    b'"' => {
                        i = string_end(text, i)?;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(i + 1);
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            None
        }
        _ => {
            let mut i = start;
            while i < bytes.len() && bytes[i] != b',' && bytes[i] != b'}' && bytes[i] != b']' {
                i += 1;
            }
            Some(i)
        }
    }
}

fn string_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = start + 1;
    let mut escape = false;
    while i < bytes.len() {
        let byte = bytes[i];
        if escape {
            escape = false;
        } else if byte == b'\\' {
            escape = true;
        } else if byte == b'"' {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

fn skip_ws(bytes: &[u8], index: &mut usize) {
    while *index < bytes.len() && bytes[*index].is_ascii_whitespace() {
        *index += 1;
    }
}

pub fn unified_diff(before: &str, after: &str, path: &Path) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "opencode.json".into());
    TextDiff::from_lines(before, after)
        .unified_diff()
        .context_radius(3)
        .header(&format!("{name} (before)"), &format!("{name} (after)"))
        .to_string()
}

fn root_string(text: &str, key: &str) -> Option<String> {
    let value: Value = jsonc_parser::parse_to_serde_value(text, &Default::default()).ok()?;
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

// ---------- snapshots ----------

pub fn create_snapshot(
    path: &Path,
    reason: &str,
    pipeline: Option<&str>,
) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|err| format!("读取配置失败：{err}"))?;
    let hash = sha256_hex(&bytes);
    let id = format!("{}-{}", now_millis(), &hash[..8]);
    let dir = snapshots_dir().join(&id);
    std::fs::create_dir_all(&dir).map_err(|err| format!("创建快照目录失败：{err}"))?;
    std::fs::write(dir.join("content"), &bytes).map_err(|err| format!("写入快照失败：{err}"))?;
    let meta = SnapshotMeta {
        id: id.clone(),
        path: path.to_string_lossy().to_string(),
        created_at: now_secs(),
        hash,
        bytes: bytes.len() as u64,
        reason: reason.into(),
        pipeline: pipeline.map(str::to_string),
    };
    crate::store::write_json(&dir.join("meta.json"), &meta)?;
    let _ = prune_snapshots(path);
    Ok(id)
}

fn prune_snapshots(path: &Path) -> Result<(), String> {
    let keep = load_settings().writeback.backups.max(1);
    let path_str = path.to_string_lossy().to_string();
    let mut snapshots = list_snapshots(Some(&path_str))?;
    snapshots.sort_by_key(|snapshot| std::cmp::Reverse(snapshot.created_at));
    for snapshot in snapshots.into_iter().skip(keep) {
        let _ = std::fs::remove_dir_all(snapshots_dir().join(&snapshot.id));
    }
    Ok(())
}

pub fn list_snapshots(path: Option<&str>) -> Result<Vec<SnapshotMeta>, String> {
    let dir = snapshots_dir();
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&dir).map_err(|err| format!("读取快照目录失败：{err}"))?
    {
        let entry = entry.map_err(|err| err.to_string())?;
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        if let Some(meta) = crate::store::read_json::<SnapshotMeta>(&entry.path().join("meta.json"))
        {
            if path.map(|p| p == meta.path.as_str()).unwrap_or(true) {
                out.push(meta);
            }
        }
    }
    out.sort_by_key(|snapshot| std::cmp::Reverse(snapshot.created_at));
    Ok(out)
}

pub fn restore_snapshot(id: &str) -> Result<String, String> {
    let dir = snapshots_dir().join(id);
    let meta: SnapshotMeta =
        crate::store::read_json(&dir.join("meta.json")).ok_or_else(|| "快照不存在".to_string())?;
    let content =
        std::fs::read(dir.join("content")).map_err(|err| format!("读取快照内容失败：{err}"))?;
    let path = PathBuf::from(&meta.path);
    if path.exists() {
        let _ = create_snapshot(&path, "pre-restore", meta.pipeline.as_deref());
    }
    write_atomic_preserve(&path, &content)?;
    Ok(meta.path)
}

pub fn diff_snapshot(id: &str) -> Result<String, String> {
    let dir = snapshots_dir().join(id);
    let meta: SnapshotMeta =
        crate::store::read_json(&dir.join("meta.json")).ok_or_else(|| "快照不存在".to_string())?;
    let before = std::fs::read_to_string(dir.join("content"))
        .map_err(|err| format!("读取快照失败：{err}"))?;
    let after =
        std::fs::read_to_string(&meta.path).map_err(|err| format!("读取当前配置失败：{err}"))?;
    Ok(unified_diff(&before, &after, Path::new(&meta.path)))
}

pub fn write_atomic_preserve(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("创建目录失败：{err}"))?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.relay-tmp",
        path.file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "opencode".into())
    ));
    {
        let mut file =
            std::fs::File::create(&tmp).map_err(|err| format!("创建临时文件失败：{err}"))?;
        file.write_all(bytes)
            .and_then(|_| file.sync_all())
            .map_err(|err| format!("写入失败：{err}"))?;
    }
    if let Ok(meta) = std::fs::metadata(path) {
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
    }
    std::fs::rename(&tmp, path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        format!("替换配置失败：{err}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
  // header
  "model": "old/model",
  // <generated:providers>
  "providers": {
    "acme": {
      "name": "Acme",
      "settings": { "baseURL": "https://x.test/v1" },
      "models": {
        "fast": { "name": "Fast" },
        "slow": { "name": "Slow", "disabled": true }
      }
    }
  }
  // </generated:providers>
}
"#;

    #[test]
    fn finds_top_level_value() {
        let span = find_top_value_span(SAMPLE, "model").unwrap();
        assert_eq!(&SAMPLE[span], "\"old/model\"");
    }

    #[test]
    fn generate_updates_model_and_enables_selected() {
        let pipeline = Pipeline {
            id: "p".into(),
            name: "P".into(),
            primary: Some("acme/slow".into()),
            fallback: vec!["acme/fast".into()],
            ..Default::default()
        };
        let (after, _warnings) = generate(SAMPLE, &pipeline).unwrap();
        assert!(after.contains("\"model\": \"acme/slow\""));
        assert!(after.contains("\"disabled\": false"));
        let root: Value = jsonc_parser::parse_to_serde_value(&after, &Default::default()).unwrap();
        assert_eq!(root.get("model").and_then(Value::as_str), Some("acme/slow"));
        assert!(after.contains("// header"));
    }

    #[test]
    fn writes_v1_provider_without_markers() {
        let v1 = r#"{
  "model": "old/model",
  "provider": {
    "acme": {
      "npm": "@ai-sdk/openai-compatible",
      "options": { "baseURL": "https://x.test/v1" },
      "models": {
        "fast": { "name": "Fast" },
        "slow": { "name": "Slow", "disabled": true }
      }
    }
  }
}"#;
        let pipeline = Pipeline {
            id: "p".into(),
            name: "P".into(),
            primary: Some("acme/slow".into()),
            fallback: vec!["acme/fast".into()],
            ..Default::default()
        };
        let (after, warnings) = generate(v1, &pipeline).unwrap();
        assert!(warnings.iter().all(|w| !w.contains("标记")));
        assert!(after.contains("\"model\": \"acme/slow\""));
        assert!(after.contains("\"disabled\": false"));
        let root: Value = jsonc_parser::parse_to_serde_value(&after, &Default::default()).unwrap();
        assert!(root.get("provider").is_some());
        assert!(root.get("providers").is_none());
    }

    #[test]
    fn rejects_missing_models() {
        let pipeline = Pipeline {
            primary: Some("acme/missing".into()),
            ..Default::default()
        };
        assert!(generate(SAMPLE, &pipeline).is_err());
    }

    fn chain(id: &str, name: &str, steps: &[&str]) -> Chain {
        Chain {
            id: id.into(),
            name: name.into(),
            description: None,
            steps: steps.iter().map(|step| step.to_string()).collect(),
            preset: true,
            updated_at: None,
        }
    }

    const CHAIN_SAMPLE: &str = r#"{
  // existing config keeps its comments
  "model": "acme/slow",
  "providers": {
    "acme": { "name": "Acme", "models": { "slow": {} } }
  }
}"#;

    #[test]
    fn adds_relay_provider_with_one_model_per_chain() {
        let chains = vec![
            chain("daily", "日常", &["acme/slow"]),
            chain("coding", "编程", &["acme/slow"]),
        ];
        let (after, warnings) = generate_chains(
            CHAIN_SAMPLE,
            &chains,
            "coding",
            "http://127.0.0.1:4010/v1",
            "tok",
        )
        .unwrap();
        assert!(warnings.is_empty());
        assert!(after.contains("// existing config keeps its comments"));
        let root: Value = jsonc_parser::parse_to_serde_value(&after, &Default::default()).unwrap();
        assert_eq!(
            root.get("model").and_then(Value::as_str),
            Some("relay/coding")
        );
        let relay = root
            .pointer("/providers/relay")
            .expect("relay provider written");
        assert_eq!(
            relay
                .pointer("/settings/baseURL")
                .and_then(Value::as_str)
                .map(|url| url.ends_with("/v1")),
            Some(true)
        );
        assert_eq!(
            relay.get("package").and_then(Value::as_str),
            Some("@opencode/ai/providers/openai-compatible")
        );
        assert!(relay.pointer("/models/daily").is_some());
        assert!(relay.pointer("/models/coding").is_some());
        // unrelated provider untouched
        assert!(root.pointer("/providers/acme").is_some());
    }

    #[test]
    fn replaces_existing_relay_block_instead_of_duplicating() {
        let first = vec![chain("daily", "日常", &["acme/slow"])];
        let (once, _) = generate_chains(
            CHAIN_SAMPLE,
            &first,
            "daily",
            "http://127.0.0.1:4010/v1",
            "tok",
        )
        .unwrap();
        let second = vec![
            chain("daily", "日常", &["acme/slow"]),
            chain("free", "免费", &["acme/slow"]),
        ];
        let (twice, _) =
            generate_chains(&once, &second, "free", "http://127.0.0.1:4010/v1", "tok").unwrap();
        let root: Value = jsonc_parser::parse_to_serde_value(&twice, &Default::default()).unwrap();
        let models = root.pointer("/providers/relay/models").unwrap();
        assert!(models.get("daily").is_some());
        assert!(models.get("free").is_some());
        assert_eq!(
            root.get("model").and_then(Value::as_str),
            Some("relay/free")
        );
        // "relay" appears exactly once as a provider key
        assert_eq!(twice.matches("\"relay\": {").count(), 1);
    }

    #[test]
    fn creates_providers_block_when_missing() {
        let text = r#"{ "model": "acme/slow" }"#;
        let chains = vec![chain("daily", "日常", &["acme/slow"])];
        let (after, warnings) =
            generate_chains(text, &chains, "daily", "http://127.0.0.1:4010/v1", "tok").unwrap();
        assert!(!warnings.is_empty());
        let root: Value = jsonc_parser::parse_to_serde_value(&after, &Default::default()).unwrap();
        assert!(root.pointer("/providers/relay/models/daily").is_some());
    }

    #[test]
    fn v1_flavor_uses_package_and_settings() {
        let text = r#"{ "provider": { "acme": { "models": {} } }, "model": "acme/x" }"#;
        let chains = vec![chain("daily", "日常", &["acme/x"])];
        let (after, _) =
            generate_chains(text, &chains, "daily", "http://127.0.0.1:4010/v1", "tok").unwrap();
        let root: Value = jsonc_parser::parse_to_serde_value(&after, &Default::default()).unwrap();
        assert!(root.get("providers").is_none());
        let relay = root.pointer("/provider/relay").unwrap();
        assert!(relay.get("package").is_some());
        assert!(relay.pointer("/settings/baseURL").is_some());
    }

    /// Manual end-to-end check against a copy of the user's live config.
    /// Run: cargo test -p relay-core preview_against_live_config_copy -- --ignored --nocapture
    #[test]
    #[ignore]
    fn preview_against_live_config_copy() {
        let home = std::env::var("HOME").unwrap_or_default();
        let src = format!("{home}/.config/opencode/opencode.jsonc");
        let before = std::fs::read_to_string(&src).expect("read live config");
        let store = crate::chains::load_store();
        let chains = crate::chains::usable_chains(&store);
        assert!(!chains.is_empty(), "no usable chains");
        let (after, warnings) = generate_chains(
            &before,
            &chains,
            &store.active,
            "http://127.0.0.1:4010/v1",
            "tok",
        )
        .expect("generate chains");
        std::fs::write("/tmp/relay-chain-preview.jsonc", &after).unwrap();
        println!("warnings: {warnings:?}");
        let root: Value =
            jsonc_parser::parse_to_serde_value(&after, &Default::default()).expect("parse after");
        assert!(
            root.pointer("/providers/relay/models").is_some(),
            "relay provider missing"
        );
        println!("model: {:?}", root.get("model").and_then(Value::as_str));
    }

    /// Re-write the live config's relay block with the correct provider field
    /// shape (manual repair helper).
    /// Run: cargo test -p relay-core repair_live_relay_block -- --ignored --nocapture
    #[test]
    #[ignore]
    fn repair_live_relay_block() {
        let home = std::env::var("HOME").unwrap_or_default();
        let path = std::path::PathBuf::from(format!("{home}/.config/opencode/opencode.jsonc"));
        let settings = crate::settings::load_settings();
        let base = format!(
            "http://{}:{}/v1",
            settings.gateway.bind, settings.gateway.port
        );
        let key = if settings.gateway.allow_anonymous {
            "relay".to_string()
        } else {
            settings.gateway.token.clone()
        };
        let store = crate::chains::load_store();
        let chains = crate::chains::usable_chains(&store);
        let result =
            apply_chains(&path, &chains, &store.active, &base, &key, None).expect("apply chains");
        println!("changed={} snapshot={}", result.changed, result.snapshot_id);
        let after = std::fs::read_to_string(&path).unwrap();
        let root: Value = jsonc_parser::parse_to_serde_value(&after, &Default::default()).unwrap();
        let relay = root.pointer("/providers/relay").expect("relay block");
        assert!(relay.get("package").is_some(), "package field missing");
        assert!(relay.get("settings").is_some(), "settings field missing");
        assert!(relay.get("npm").is_none());
    }
}
