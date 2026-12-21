//! User-defined model chains ("链路"): ordered primary → fallback lists the
//! local gateway routes through, and which can be written into the OpenCode
//! config as a single `relay` provider exposing one model per chain.

use crate::catalog;
use crate::scoring::{load_scorebook, score_catalog, ScoredModel};
use crate::store::{now_secs, read_json, write_json};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Chain {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    /// Ordered `provider/model` refs: first is the primary, the rest fallbacks.
    pub steps: Vec<String>,
    /// Whether this chain came from the built-in presets.
    pub preset: bool,
    pub updated_at: Option<u64>,
}

impl Default for Chain {
    fn default() -> Self {
        Self {
            id: "daily".into(),
            name: "日常".into(),
            description: None,
            steps: Vec::new(),
            preset: true,
            updated_at: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChainStore {
    pub active: String,
    pub chains: Vec<Chain>,
}

impl Default for ChainStore {
    fn default() -> Self {
        Self {
            active: "daily".into(),
            chains: Vec::new(),
        }
    }
}

pub fn chains_path() -> PathBuf {
    crate::store::data_dir().join("chains.json")
}

fn pick<F, K>(models: &[&ScoredModel], filter: F, key: K, take: usize) -> Vec<String>
where
    F: Fn(&ScoredModel) -> bool,
    K: Fn(&ScoredModel) -> f64,
{
    let mut list: Vec<&ScoredModel> = models
        .iter()
        .copied()
        .filter(|model| filter(model))
        .collect();
    list.sort_by(|a, b| {
        key(b)
            .partial_cmp(&key(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut out: Vec<String> = Vec::new();
    for model in list {
        if out.len() >= take {
            break;
        }
        if !out.contains(&model.key) {
            out.push(model.key.clone());
        }
    }
    out
}

/// Built-in chains derived from the current catalog/scoring data: daily by
/// total score, coding by capability, long by context window, free by price.
fn build_presets() -> Vec<Chain> {
    let catalog = catalog::load_catalog();
    let book = load_scorebook();
    let scored = score_catalog(&catalog, &book);
    // Console-hosted `opencode` models only work inside the OpenCode client
    // (HTTP API returns 429 "Free models work in OpenCode"), so they can never
    // be part of a proxy chain.
    let usable: Vec<&ScoredModel> = scored
        .iter()
        .filter(|model| {
            model.score.selectable && model.provider != "opencode" && model.provider != "relay"
        })
        .collect();

    let total = |model: &ScoredModel| model.score.total.unwrap_or(0.0);
    let capability = |model: &ScoredModel| model.score.capability.unwrap_or(0.0);
    let context = |model: &ScoredModel| model.context.unwrap_or(0) as f64;
    let is_free = |model: &ScoredModel| {
        model.cost_input.unwrap_or(1.0) == 0.0 && model.cost_output.unwrap_or(1.0) == 0.0
    };
    let any = |_: &ScoredModel| true;

    let daily = pick(&usable, any, total, 3);
    let coding = pick(&usable, any, capability, 3);
    let long = pick(&usable, any, context, 3);
    let mut free = pick(&usable, is_free, total, 3);
    if free.is_empty() {
        free = daily.clone();
    }

    let stamp = Some(now_secs());
    vec![
        Chain {
            id: "daily".into(),
            name: "日常".into(),
            description: Some("综合分最高的三档顺序回退，适合日常对话与轻量任务。".into()),
            steps: daily,
            preset: true,
            updated_at: stamp,
        },
        Chain {
            id: "coding".into(),
            name: "编程".into(),
            description: Some("按能力分挑选，优先代码能力强的模型。".into()),
            steps: coding,
            preset: true,
            updated_at: stamp,
        },
        Chain {
            id: "long".into(),
            name: "长文".into(),
            description: Some("按上下文窗口挑选，适合长文档与大代码库。".into()),
            steps: long,
            preset: true,
            updated_at: stamp,
        },
        Chain {
            id: "free".into(),
            name: "免费优先".into(),
            description: Some("只用免费模型，按综合分排序回退。".into()),
            steps: free,
            preset: true,
            updated_at: stamp,
        },
    ]
}

pub fn load_store() -> ChainStore {
    let mut store = read_json::<ChainStore>(&chains_path()).unwrap_or_default();
    if store.chains.is_empty() {
        store.chains = build_presets();
        if store.chains.is_empty() {
            store.chains.push(Chain::default());
        }
    }
    if !store.chains.iter().any(|chain| chain.id == store.active) {
        store.active = store.chains[0].id.clone();
    }
    store
}

pub fn save_store(store: &ChainStore) -> Result<(), String> {
    write_json(&chains_path(), store)
}

pub fn active_chain(store: &ChainStore) -> Option<&Chain> {
    store
        .chains
        .iter()
        .find(|chain| chain.id == store.active)
        .or_else(|| store.chains.first())
}

/// Insert or replace a chain (by id). Presets can be edited; new chains are
/// flagged as custom.
pub fn upsert(mut chain: Chain) -> Result<ChainStore, String> {
    if chain.id.trim().is_empty() {
        chain.id = format!("chain-{}", now_secs());
    }
    if chain.name.trim().is_empty() {
        chain.name = chain.id.clone();
    }
    chain.steps.retain(|step| !step.trim().is_empty());
    chain.updated_at = Some(now_secs());
    let mut store = load_store();
    match store.chains.iter_mut().find(|item| item.id == chain.id) {
        Some(existing) => {
            let preset = existing.preset;
            *existing = Chain { preset, ..chain };
        }
        None => store.chains.push(chain),
    }
    save_store(&store)?;
    Ok(store)
}

/// Remove the given `provider/model` step refs from **every** chain and save
/// the store once. Used by the diagnostics quick fixes ("从链路移出"): removing
/// a broken model from routing is enough to stop the chain errors, and the
/// gateway is refreshed by the caller so the change applies immediately.
///
/// Returns the names of the chains that actually changed.
pub fn remove_steps(models: &[String]) -> Result<Vec<String>, String> {
    let mut store = load_store();
    let changed = strip_steps(&mut store, models);
    if !changed.is_empty() {
        save_store(&store)?;
    }
    Ok(changed)
}

/// Pure core of [`remove_steps`]: mutate the store in place and report which
/// chain names changed. Chains that end up empty are kept (but empty chains
/// are skipped by the gateway and `usable_chains`), so the user can refill them
/// on the chains page instead of silently losing a preset.
fn strip_steps(store: &mut ChainStore, models: &[String]) -> Vec<String> {
    let targets: Vec<String> = models
        .iter()
        .map(|model| model.trim().to_string())
        .filter(|model| !model.is_empty())
        .collect();
    let mut changed: Vec<String> = Vec::new();
    for chain in store.chains.iter_mut() {
        let before = chain.steps.len();
        chain
            .steps
            .retain(|step| !targets.iter().any(|target| target == step));
        if chain.steps.len() != before {
            chain.updated_at = Some(now_secs());
            changed.push(chain.name.clone());
        }
    }
    changed
}

pub fn delete(id: &str) -> Result<ChainStore, String> {
    let mut store = load_store();
    if store.chains.len() <= 1 {
        return Err("至少要保留一条链路".into());
    }
    store.chains.retain(|chain| chain.id != id);
    if store.active == id {
        store.active = store.chains[0].id.clone();
    }
    save_store(&store)?;
    Ok(store)
}

pub fn activate(id: &str) -> Result<ChainStore, String> {
    let mut store = load_store();
    if !store.chains.iter().any(|chain| chain.id == id) {
        return Err(format!("找不到链路 `{id}`"));
    }
    store.active = id.to_string();
    save_store(&store)?;
    Ok(store)
}

/// Chains that actually have steps (used by the gateway and writeback).
pub fn usable_chains(store: &ChainStore) -> Vec<Chain> {
    store
        .chains
        .iter()
        .filter(|chain| !chain.steps.is_empty())
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::Chain;

    #[test]
    fn chain_steps_are_ordered() {
        let chain = Chain {
            steps: vec!["a/x".into(), "b/y".into()],
            ..Default::default()
        };
        assert_eq!(chain.steps[0], "a/x");
        assert_eq!(chain.steps[1], "b/y");
    }

    #[test]
    fn remove_steps_only_touches_chains_that_reference_them() {
        let chain = |id: &str, name: &str, steps: &[&str]| Chain {
            id: id.into(),
            name: name.into(),
            steps: steps.iter().map(|step| step.to_string()).collect(),
            updated_at: None,
            ..Default::default()
        };
        let mut store = super::ChainStore {
            active: "daily".into(),
            chains: vec![
                chain("daily", "日常", &["a/x", "b/y", "a/x"]),
                chain("coding", "编程", &["a/x", "c/z"]),
                chain("long", "长文", &["b/y"]),
            ],
        };

        let changed = super::strip_steps(&mut store, &["a/x".into(), " ".into()]);
        assert_eq!(changed, vec!["日常".to_string(), "编程".to_string()]);
        // Every matching step is dropped, not just the first occurrence.
        assert_eq!(store.chains[0].steps, vec!["b/y".to_string()]);
        assert_eq!(store.chains[1].steps, vec!["c/z".to_string()]);
        assert_eq!(store.chains[2].steps, vec!["b/y".to_string()]);
        assert!(store.chains[0].updated_at.is_some());
        assert!(store.chains[2].updated_at.is_none());

        // Nothing references the model anymore: a second pass changes nothing.
        assert!(super::strip_steps(&mut store, &["a/x".into()]).is_empty());
    }
}
