//! Persisted results of `/models` and chat connectivity probes.
//!
//! The cache is keyed by config path, provider id and probe mode. UI reads it
//! when a provider card is opened, and every new probe overwrites the entry.

use crate::probe::ProbeResult;
use crate::store::{data_dir, now_secs, read_json, write_json};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

const MAX_ENTRIES: usize = 300;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedProbe {
    pub checked_at: u64,
    pub result: ProbeResult,
}

fn cache_path() -> PathBuf {
    data_dir().join("probes.json")
}

fn key(config_path: &str, provider_id: &str, mode: &str) -> String {
    format!("{config_path}|{provider_id}|{mode}")
}

fn load_all() -> BTreeMap<String, CachedProbe> {
    read_json(&cache_path()).unwrap_or_default()
}

fn save_all(map: &BTreeMap<String, CachedProbe>) -> Result<(), String> {
    let mut entries: Vec<(&String, &CachedProbe)> = map.iter().collect();
    entries.sort_by_key(|(_, entry)| std::cmp::Reverse(entry.checked_at));
    let pruned: BTreeMap<String, CachedProbe> = entries
        .into_iter()
        .take(MAX_ENTRIES)
        .map(|(key, entry)| (key.clone(), entry.clone()))
        .collect();
    write_json(&cache_path(), &pruned)
}

pub fn save(config_path: &str, provider_id: &str, mode: &str, result: &ProbeResult) {
    let mut map = load_all();
    map.insert(
        key(config_path, provider_id, mode),
        CachedProbe {
            checked_at: now_secs(),
            result: result.clone(),
        },
    );
    let _ = save_all(&map);
}

pub fn load(config_path: &str, provider_id: &str, mode: &str) -> Option<CachedProbe> {
    load_all().remove(&key(config_path, provider_id, mode))
}

/// Drop cached probes for one provider (used when its key is deleted).
pub fn clear(config_path: &str, provider_id: &str) {
    let mut map = load_all();
    let prefix = format!("{config_path}|{provider_id}|");
    map.retain(|key, _| !key.starts_with(&prefix));
    let _ = save_all(&map);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(mode: &str, ok: bool) -> ProbeResult {
        ProbeResult {
            ok,
            mode: mode.into(),
            endpoint: "https://example.test/v1/models".into(),
            status: Some(200),
            latency_ms: 12,
            model_count: Some(2),
            sample: vec!["a".into(), "b".into()],
            models: vec!["a".into(), "b".into()],
            model_details: Vec::new(),
            message: None,
            error: None,
            auth_source: "vault".into(),
        }
    }

    #[test]
    fn cache_key_is_scoped_by_mode() {
        assert_ne!(key("c", "p", "models"), key("c", "p", "chat"));
    }

    #[test]
    fn serializes_roundtrip() {
        let entry = CachedProbe {
            checked_at: 1,
            result: sample("models", true),
        };
        let text = serde_json::to_string(&entry).unwrap();
        let back: CachedProbe = serde_json::from_str(&text).unwrap();
        assert!(back.result.ok);
        assert_eq!(back.result.model_count, Some(2));
        assert_eq!(back.checked_at, 1);
    }
}
