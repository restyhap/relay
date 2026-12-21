use crate::store::{data_dir, read_json, write_json};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A provider endpoint preset.
///
/// Built-ins live in `data/presets.json`; user presets live in
/// `custom_presets.json` under the app data directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Preset {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub package: String,
    pub env: String,
    /// openai | anthropic | google | none
    pub auth_style: String,
    /// aggregator | lab | cloud | cn | local
    pub category: String,
    pub docs: String,
    pub note: String,
    pub native: bool,
    pub custom: bool,
}

impl Default for Preset {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            base_url: String::new(),
            package: "@opencode/ai/providers/openai-compatible".into(),
            env: String::new(),
            auth_style: "openai".into(),
            category: "aggregator".into(),
            docs: String::new(),
            note: String::new(),
            native: false,
            custom: true,
        }
    }
}

const BUILTIN: &str = include_str!("../data/presets.json");

pub fn builtin_presets() -> Vec<Preset> {
    serde_json::from_str(BUILTIN).unwrap_or_default()
}

pub fn custom_presets_path() -> PathBuf {
    data_dir().join("custom_presets.json")
}

pub fn load_custom_presets() -> Vec<Preset> {
    read_json(&custom_presets_path()).unwrap_or_default()
}

/// Built-ins overridden by custom presets with the same id.
pub fn presets() -> Vec<Preset> {
    let mut list = builtin_presets();
    for mut preset in load_custom_presets() {
        preset.custom = true;
        match list.iter_mut().find(|item| item.id == preset.id) {
            Some(existing) => *existing = preset,
            None => list.push(preset),
        }
    }
    list
}

pub fn save_custom_preset(mut preset: Preset) -> Result<(), String> {
    preset.id = preset.id.trim().to_string();
    preset.name = preset.name.trim().to_string();
    if preset.id.is_empty() {
        return Err("厂商 ID 不能为空".into());
    }
    if !preset
        .id
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.')
    {
        return Err("厂商 ID 只能包含字母、数字、-、_、.".into());
    }
    if preset.name.is_empty() {
        preset.name = preset.id.clone();
    }
    if !matches!(
        preset.auth_style.as_str(),
        "openai" | "anthropic" | "google" | "none"
    ) {
        preset.auth_style = "openai".into();
    }
    if !matches!(
        preset.category.as_str(),
        "aggregator" | "lab" | "cloud" | "cn" | "local"
    ) {
        preset.category = "aggregator".into();
    }
    preset.custom = true;
    preset.native = false;
    if preset.package.trim().is_empty() {
        preset.package = "@opencode/ai/providers/openai-compatible".into();
    }

    let mut list = load_custom_presets();
    match list.iter_mut().find(|item| item.id == preset.id) {
        Some(existing) => *existing = preset,
        None => list.push(preset),
    }
    write_json(&custom_presets_path(), &list)
}

pub fn delete_custom_preset(id: &str) -> Result<(), String> {
    let mut list = load_custom_presets();
    list.retain(|preset| preset.id != id);
    write_json(&custom_presets_path(), &list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_presets_are_valid_and_unique() {
        let list = builtin_presets();
        assert!(list.len() >= 40);
        let mut ids: Vec<&str> = list.iter().map(|preset| preset.id.as_str()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), list.len());
        assert!(list.iter().all(|preset| !preset.name.is_empty()));
        assert!(list
            .iter()
            .filter(|preset| preset.category != "local")
            .all(|preset| !preset.base_url.is_empty()));
    }

    #[test]
    fn presets_serialize_with_custom_flag() {
        let list = presets();
        let value = serde_json::to_value(&list).unwrap();
        let items = value.as_array().unwrap();
        assert_eq!(items.len(), list.len());
        assert!(items[0].get("baseUrl").is_some());
        assert!(items[0].get("authStyle").is_some());
        assert!(items[0].get("custom").is_some());
    }
}
