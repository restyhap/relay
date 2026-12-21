//! Read and write arbitrary top-level config sections while preserving the
//! surrounding JSONC text.

use crate::store::sha256_hex;
use crate::writeback::{create_snapshot, write_atomic_preserve};
use jsonc_parser::ast::Value as AstValue;
use jsonc_parser::{parse_to_ast, parse_to_serde_value, CollectOptions, ParseOptions};
use serde_json::{Map, Value};
use std::path::Path;

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SectionWriteResult {
    pub path: String,
    pub hash: String,
}

fn line_indent(text: &str, pos: usize) -> String {
    let start = text[..pos].rfind('\n').map(|index| index + 1).unwrap_or(0);
    text[start..pos]
        .chars()
        .take_while(|ch| *ch == ' ' || *ch == '\t')
        .collect()
}

/// Return only the requested top-level keys.
pub fn read_sections(path: &Path, keys: &[String]) -> Result<Value, String> {
    let text = std::fs::read_to_string(path).map_err(|err| format!("读取配置失败：{err}"))?;
    let root: Value = parse_to_serde_value(&text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let object = root.as_object().ok_or("配置根节点不是对象")?;
    let mut out = Map::new();
    for key in keys {
        if let Some(value) = object.get(key) {
            out.insert(key.clone(), value.clone());
        }
    }
    Ok(Value::Object(out))
}

/// Set or replace a top-level key. `Value::Null` removes it.
pub fn set_section(path: &Path, key: &str, value: &Value) -> Result<SectionWriteResult, String> {
    if key.trim().is_empty() || key.contains('"') {
        return Err("配置键无效".into());
    }
    let text = std::fs::read_to_string(path).map_err(|err| format!("读取配置失败：{err}"))?;
    let parsed = parse_to_ast(&text, &CollectOptions::default(), &ParseOptions::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let Some(AstValue::Object(root)) = parsed.value else {
        return Err("配置根节点不是对象".into());
    };
    let encoded_key = serde_json::to_string(key).map_err(|err| format!("编码失败：{err}"))?;
    let pretty = serde_json::to_string_pretty(value).map_err(|err| format!("序列化失败：{err}"))?;
    let existing = root
        .properties
        .iter()
        .find(|prop| prop.name.as_str() == key);

    let updated = if value.is_null() {
        if let Some(prop) = existing {
            remove_property(&text, prop.range.start, prop.range.end)
        } else {
            return Ok(SectionWriteResult {
                path: path.to_string_lossy().to_string(),
                hash: sha256_hex(text.as_bytes()),
            });
        }
    } else if let Some(prop) = existing {
        let indent = line_indent(&text, prop.range.start);
        let replacement = format!(
            "{encoded_key}: {}",
            pretty.replace('\n', &format!("\n{indent}"))
        );
        let mut out = String::with_capacity(text.len() + replacement.len());
        out.push_str(&text[..prop.range.start]);
        out.push_str(&replacement);
        out.push_str(&text[prop.range.end..]);
        out
    } else {
        // Insert after the last property (or right after `{`) so a trailing
        // comment before `}` cannot swallow the comma.
        let (insert_at, leading) = match root.properties.last() {
            Some(last) => (last.range.end, ","),
            None => (root.range.start + 1, ""),
        };
        let root_indent = line_indent(&text, root.range.start);
        let indent = format!("{root_indent}  ");
        let block = format!(
            "{leading}\n{indent}{encoded_key}: {}",
            pretty.replace('\n', &format!("\n{indent}"))
        );
        let mut out = String::with_capacity(text.len() + block.len());
        out.push_str(&text[..insert_at]);
        out.push_str(&block);
        out.push_str(&text[insert_at..]);
        out
    };

    parse_to_serde_value::<Value>(&updated, &Default::default())
        .map_err(|err| format!("写入后解析失败：{err}"))?;
    let _ = create_snapshot(path, "config-section", None);
    write_atomic_preserve(path, updated.as_bytes())?;
    Ok(SectionWriteResult {
        path: path.to_string_lossy().to_string(),
        hash: sha256_hex(updated.as_bytes()),
    })
}

fn remove_property(text: &str, start: usize, end: usize) -> String {
    let bytes = text.as_bytes();
    let mut start = start;
    let mut end = end;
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
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..start]);
    out.push_str(&text[end..]);
    out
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

    #[test]
    fn reads_only_requested_keys() {
        let file = temp(r#"{ "a": 1, "b": { "c": 2 } }"#);
        let value = read_sections(file.path(), &["b".into()]).unwrap();
        assert!(value.get("b").is_some());
        assert!(value.get("a").is_none());
    }

    #[test]
    fn replaces_and_inserts_block() {
        let file = temp(r#"{ "model": "x", "agent": { "a": { "model": "m" } } }"#);
        set_section(
            file.path(),
            "agent",
            &serde_json::json!({"b": {"model": "n"}}),
        )
        .unwrap();
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert!(value.pointer("/agent/b").is_some());
        assert!(value.pointer("/agent/a").is_none());
        set_section(file.path(), "skills", &serde_json::json!(["a"])).unwrap();
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert!(value.pointer("/skills/0").is_some());
    }

    #[test]
    fn null_removes_key() {
        let file = temp(r#"{ "a": 1, "b": 2 }"#);
        set_section(file.path(), "a", &Value::Null).unwrap();
        let text = std::fs::read_to_string(file.path()).unwrap();
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert!(value.get("a").is_none());
        assert!(value.get("b").is_some());
    }

    #[test]
    fn inserts_before_trailing_comment() {
        let file = temp("{\n  \"a\": 1\n  // keep me\n}\n");
        set_section(file.path(), "b", &serde_json::json!(2)).unwrap();
        let text = std::fs::read_to_string(file.path()).unwrap();
        assert!(text.contains("// keep me"));
        let value: Value = parse_to_serde_value(&text, &Default::default()).unwrap();
        assert_eq!(value.get("a"), Some(&serde_json::json!(1)));
        assert_eq!(value.get("b"), Some(&serde_json::json!(2)));
    }
}
