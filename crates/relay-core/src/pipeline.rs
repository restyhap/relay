use crate::store::{now_secs, read_json, write_json};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Pipeline {
    pub id: String,
    pub name: String,
    /// `provider/model` reference.
    pub primary: Option<String>,
    /// Ordered fallback list.
    pub fallback: Vec<String>,
    /// Optional role → model mapping (for agents).
    pub roles: BTreeMap<String, String>,
    pub updated_at: Option<u64>,
}

impl Default for Pipeline {
    fn default() -> Self {
        Self {
            id: "default".into(),
            name: "默认策略".into(),
            primary: None,
            fallback: Vec::new(),
            roles: BTreeMap::new(),
            updated_at: None,
        }
    }
}

impl Pipeline {
    pub fn order(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(primary) = &self.primary {
            if !primary.trim().is_empty() {
                out.push(primary.clone());
            }
        }
        for key in &self.fallback {
            if !key.trim().is_empty() && !out.contains(key) {
                out.push(key.clone());
            }
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PipelineStore {
    pub active: String,
    pub pipelines: Vec<Pipeline>,
}

impl Default for PipelineStore {
    fn default() -> Self {
        Self {
            active: "default".into(),
            pipelines: vec![Pipeline::default()],
        }
    }
}

pub fn pipelines_path() -> PathBuf {
    crate::store::data_dir().join("pipelines.json")
}

pub fn load_store() -> PipelineStore {
    let mut store = read_json::<PipelineStore>(&pipelines_path()).unwrap_or_default();
    if store.pipelines.is_empty() {
        store.pipelines.push(Pipeline::default());
    }
    if !store.pipelines.iter().any(|p| p.id == store.active) {
        store.active = store.pipelines[0].id.clone();
    }
    store
}

pub fn save_store(store: &PipelineStore) -> Result<(), String> {
    write_json(&pipelines_path(), store)
}

pub fn active_pipeline() -> Pipeline {
    let store = load_store();
    store
        .pipelines
        .iter()
        .find(|p| p.id == store.active)
        .cloned()
        .unwrap_or_default()
}

pub fn upsert(pipeline: Pipeline) -> Result<PipelineStore, String> {
    let mut store = load_store();
    let mut pipeline = pipeline;
    pipeline.updated_at = Some(now_secs());
    if pipeline.id.trim().is_empty() {
        pipeline.id = format!("pipeline-{}", now_secs());
    }
    if pipeline.name.trim().is_empty() {
        pipeline.name = pipeline.id.clone();
    }
    match store
        .pipelines
        .iter_mut()
        .find(|existing| existing.id == pipeline.id)
    {
        Some(existing) => *existing = pipeline,
        None => store.pipelines.push(pipeline),
    }
    save_store(&store)?;
    Ok(store)
}

pub fn delete(id: &str) -> Result<PipelineStore, String> {
    let mut store = load_store();
    store.pipelines.retain(|p| p.id != id);
    if store.pipelines.is_empty() {
        store.pipelines.push(Pipeline::default());
    }
    if !store.pipelines.iter().any(|p| p.id == store.active) {
        store.active = store.pipelines[0].id.clone();
    }
    save_store(&store)?;
    Ok(store)
}

pub fn set_active(id: &str) -> Result<PipelineStore, String> {
    let mut store = load_store();
    if store.pipelines.iter().any(|p| p.id == id) {
        store.active = id.to_string();
        save_store(&store)?;
    }
    Ok(store)
}
