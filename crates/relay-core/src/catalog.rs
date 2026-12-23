use crate::probe::{fetch_models, provider_endpoint};
use crate::secrets::resolve_for_provider;
use crate::settings::ensure_app_dir;
use crate::store::{now_secs, read_json, write_json};
use crate::types::ConfigSummary;
use crate::types::ModelInfo;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CatalogModel {
    /// `provider/model` as used in OpenCode config.
    pub key: String,
    pub provider: String,
    /// Upstream model id (`modelID` override or key).
    pub model_id: String,
    pub name: Option<String>,
    pub context: Option<u64>,
    pub output: Option<u64>,
    pub cost_input: Option<f64>,
    pub cost_output: Option<f64>,
    pub cost_cache_read: Option<f64>,
    pub input_modalities: Vec<String>,
    pub tools: Option<bool>,
    pub reasoning: Option<bool>,
    pub disabled: bool,
    /// available | unavailable（兼容旧字段；由 lifecycle 同步维护）
    pub status: String,
    pub last_error: Option<String>,
    pub last_seen: Option<u64>,
    /// config | sync
    pub source: String,
    /// unknown | candidate | available | suspect | delisted | archived
    pub lifecycle: String,
    /// 首次确认缺失 / 运行时 not_found 的时间（Unix 秒）。
    pub missing_since: Option<u64>,
    /// 连续拉取确认缺失的次数（endpoint 证据）。
    pub confirmations: u32,
    pub last_checked: Option<u64>,
    /// endpoint | catalog | runtime
    pub evidence: Option<String>,
    /// 疑似继任/更名模型（provider/model）。
    pub replacement: Option<String>,
    pub first_seen: Option<u64>,
    /// flagship | standard | small（仅新发现候选有值）。
    pub tier: Option<String>,
    /// 批量引入时自动激活且尚未点击「查看」的候选。
    #[serde(default)]
    pub auto_imported: bool,
}

impl Default for CatalogModel {
    fn default() -> Self {
        Self {
            key: String::new(),
            provider: String::new(),
            model_id: String::new(),
            name: None,
            context: None,
            output: None,
            cost_input: None,
            cost_output: None,
            cost_cache_read: None,
            input_modalities: Vec::new(),
            tools: None,
            reasoning: None,
            disabled: false,
            status: "unknown".into(),
            last_error: None,
            last_seen: None,
            source: "config".into(),
            lifecycle: "unknown".into(),
            missing_since: None,
            confirmations: 0,
            last_checked: None,
            evidence: None,
            replacement: None,
            first_seen: None,
            tier: None,
            auto_imported: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Catalog {
    pub updated_at: Option<u64>,
    pub models: Vec<CatalogModel>,
}

pub fn catalog_path() -> PathBuf {
    ensure_app_dir()
        .map(|dir| dir.join("catalog.json"))
        .unwrap_or_else(|_| PathBuf::from("catalog.json"))
}

pub fn load_catalog() -> Catalog {
    read_json(&catalog_path()).unwrap_or_default()
}

/// 进程内 catalog 读改写锁：调度器、网关与命令并发更新状态时串行化，
/// 防止丢失生命周期确认次数或覆盖新模型。
pub fn lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn save_catalog(catalog: &Catalog) -> Result<(), String> {
    write_json(&catalog_path(), catalog)
}

/// Rebuild the config-derived catalog while preserving sync status.
pub fn catalog_from_configs(configs: &[ConfigSummary]) -> Catalog {
    let previous = load_catalog();
    rebuild_from_configs(previous, configs)
}

/// 与 [`catalog_from_configs`] 相同，但由调用方传入上一次的目录，
/// 便于在持有 [`lock`] 时做读改写（避免递归加锁）。
pub fn rebuild_from_configs(previous: Catalog, configs: &[ConfigSummary]) -> Catalog {
    let previous: BTreeMap<String, CatalogModel> = previous
        .models
        .into_iter()
        .map(|model| (model.key.clone(), model))
        .collect();
    let mut models: BTreeMap<String, CatalogModel> = BTreeMap::new();

    for config in configs {
        for provider in &config.providers {
            for model in &provider.models {
                let key = format!("{}/{}", provider.id, model.id);
                if models.contains_key(&key) {
                    continue;
                }
                let old = previous.get(&key);
                models.insert(
                    key.clone(),
                    CatalogModel {
                        key,
                        provider: provider.id.clone(),
                        model_id: model.model_id.clone().unwrap_or_else(|| model.id.clone()),
                        name: model.name.clone(),
                        context: model.context,
                        output: model.output,
                        cost_input: model.cost_input,
                        cost_output: model.cost_output,
                        cost_cache_read: model.cost_cache_read,
                        input_modalities: model.input_modalities.clone(),
                        tools: model.tools,
                        reasoning: model.reasoning,
                        disabled: model.disabled,
                        status: old
                            .map(|entry| entry.status.clone())
                            .unwrap_or_else(|| "unknown".into()),
                        last_error: old.and_then(|entry| entry.last_error.clone()),
                        last_seen: old.and_then(|entry| entry.last_seen),
                        source: "config".into(),
                        lifecycle: old
                            .map(|entry| {
                                if entry.lifecycle.is_empty() {
                                    "unknown".to_string()
                                } else {
                                    entry.lifecycle.clone()
                                }
                            })
                            .unwrap_or_else(|| "unknown".into()),
                        missing_since: old.and_then(|entry| entry.missing_since),
                        confirmations: old.map(|entry| entry.confirmations).unwrap_or(0),
                        last_checked: old.and_then(|entry| entry.last_checked),
                        evidence: old.and_then(|entry| entry.evidence.clone()),
                        replacement: old.and_then(|entry| entry.replacement.clone()),
                        first_seen: old.and_then(|entry| entry.first_seen),
                        tier: old.and_then(|entry| entry.tier.clone()),
                        auto_imported: old.map(|entry| entry.auto_imported).unwrap_or(false),
                    },
                );
            }
        }
    }

    Catalog {
        updated_at: Some(now_secs()),
        models: models.into_values().collect(),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncOutcome {
    pub provider: String,
    pub fetched: usize,
    pub added: usize,
    pub available: usize,
    pub error: Option<String>,
}

/// Fetch `/models` for one provider and merge the result into the catalog.
pub async fn sync_provider(config_path: &Path, provider_id: &str) -> SyncOutcome {
    let Some(_probe_permit) = crate::probe_guard::try_acquire(config_path, provider_id) else {
        return SyncOutcome {
            provider: provider_id.into(),
            fetched: 0,
            added: 0,
            available: 0,
            error: Some("该厂商正在进行真实可用性测试，请稍后同步模型列表".into()),
        };
    };
    let (base_url, auth_style) = match provider_endpoint(config_path, provider_id) {
        Ok(info) => info,
        Err(err) => {
            return SyncOutcome {
                provider: provider_id.into(),
                fetched: 0,
                added: 0,
                available: 0,
                error: Some(err),
            }
        }
    };
    let credential = resolve_for_provider(config_path, provider_id);
    let key = credential.secret.as_deref();
    let models = match fetch_models(&base_url, &auth_style, key).await {
        Ok(models) => models,
        Err(err) => {
            return SyncOutcome {
                provider: provider_id.into(),
                fetched: 0,
                added: 0,
                available: 0,
                error: Some(err),
            }
        }
    };

    drop(_probe_permit);
    match merge_models(provider_id, &models) {
        Ok((added, available)) => SyncOutcome {
            provider: provider_id.into(),
            fetched: models.len(),
            added,
            available,
            error: None,
        },
        Err(error) => SyncOutcome {
            provider: provider_id.into(),
            fetched: models.len(),
            added: 0,
            available: 0,
            error: Some(error),
        },
    }
}

/// Merge fetched model ids into the catalog and mark them available.
pub fn merge_models(provider_id: &str, models: &[ModelInfo]) -> Result<(usize, usize), String> {
    let _guard = lock();
    merge_models_unlocked(provider_id, models)
}

fn merge_models_unlocked(
    provider_id: &str,
    models: &[ModelInfo],
) -> Result<(usize, usize), String> {
    let mut catalog = load_catalog();
    let now = now_secs();
    let mut added = 0usize;
    let mut available = 0usize;
    let existing: BTreeMap<String, usize> = catalog
        .models
        .iter()
        .enumerate()
        .map(|(index, model)| (model.key.clone(), index))
        .collect();

    for info in models {
        let canonical = crate::provider::canonical_model_id(provider_id, &info.id);
        let display_id = canonical.unwrap_or(&info.id);
        let key = format!("{provider_id}/{display_id}");
        if let Some(index) = existing.get(&key) {
            let model = &mut catalog.models[*index];
            model.status = "available".into();
            model.last_error = None;
            model.last_seen = Some(now);
            if model.lifecycle.is_empty() || model.lifecycle == "unknown" {
                model.lifecycle = "available".into();
                model.missing_since = None;
                model.confirmations = 0;
            }
            if model.first_seen.is_none() {
                model.first_seen = Some(now);
            }
            if model.tools.is_none() {
                model.tools = info.tools;
            }
            if model.reasoning.is_none() {
                model.reasoning = info.reasoning;
            }
            if model.name.is_none() {
                model.name = crate::provider::canonical_model_name(provider_id, display_id)
                    .map(str::to_string)
                    .or_else(|| info.name.clone())
                    .or_else(|| Some(display_id.to_string()));
            }
            if model.context.is_none() {
                model.context = info.context;
            }
            if model.output.is_none() {
                model.output = info.output;
            }
            if model.cost_input.is_none() {
                model.cost_input = info.cost_input;
            }
            if model.cost_output.is_none() {
                model.cost_output = info.cost_output;
            }
            if model.cost_cache_read.is_none() {
                model.cost_cache_read = info.cost_cache_read;
            }
            available += 1;
        } else {
            catalog.models.push(CatalogModel {
                key,
                provider: provider_id.into(),
                model_id: display_id.to_string(),
                name: crate::provider::canonical_model_name(provider_id, display_id)
                    .map(str::to_string)
                    .or_else(|| info.name.clone())
                    .or_else(|| Some(display_id.to_string())),
                context: info.context,
                output: info.output,
                cost_input: info.cost_input,
                cost_output: info.cost_output,
                cost_cache_read: info.cost_cache_read,
                tools: info.tools,
                reasoning: info.reasoning,
                status: "available".into(),
                lifecycle: "available".into(),
                last_seen: Some(now),
                first_seen: Some(now),
                last_checked: Some(now),
                evidence: Some("sync".into()),
                source: "sync".into(),
                ..Default::default()
            });
            added += 1;
            available += 1;
        }
    }
    catalog.updated_at = Some(now);
    catalog.models.sort_by(|a, b| a.key.cmp(&b.key));
    save_catalog(&catalog)?;
    Ok((added, available))
}

pub fn mark_unavailable(provider_id: &str, model_id: &str, error: &str) {
    let _guard = lock();
    let mut catalog = load_catalog();
    let key = format!("{provider_id}/{model_id}");
    if let Some(model) = catalog.models.iter_mut().find(|model| model.key == key) {
        model.status = "unavailable".into();
        if model.lifecycle != "delisted" {
            model.lifecycle = "suspect".into();
        }
        model.last_error = Some(error.to_string());
        model.last_seen = Some(now_secs());
        let _ = save_catalog(&catalog);
    }
}

pub fn unique_providers(catalog: &Catalog) -> Vec<String> {
    let mut providers: Vec<String> = catalog
        .models
        .iter()
        .map(|model| model.provider.clone())
        .collect();
    providers.sort();
    providers.dedup();
    providers
}
