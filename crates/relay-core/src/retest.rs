//! 厂商模型检测任务：以 `/models` 为唯一真实结果。
//!
//! 执行一次 `/models` 请求，把模型列表、元数据与价格同步到 OpenCode 配置文件，
//! 并在配置文件的模型条目 `__relay` 中写入：
//! - `delisted`：本次 `/models` 未列出（保留条目等待手动删除）；
//! - `newModel`：相对检测前新发现并写入配置的模型。
//!
//! 同时统计新增、保留、下架与恢复数量，保存任务报告供界面读取。

use crate::probe::{
    config_models_with_state, fetch_models, provider_endpoint,
};
use crate::probe_guard;
use crate::provider::{
    apply_models, canonical_model_id, delisted_model_keys, update_model_relay_meta,
    ModelRelayUpdate,
};
use crate::secrets::{resolve_for_provider, Credential};
use crate::store::{data_dir, now_secs, read_json, write_json};
use crate::types::ModelInfo;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

const MAX_REPORT_ENTRIES: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRetestReport {
    pub config_path: String,
    pub provider_id: String,
    pub endpoint: String,
    pub auth_source: String,
    pub checked_at: u64,
    pub duration_ms: u64,
    /// Config model entries after this check.
    pub total: usize,
    pub models_ok: bool,
    pub models_count: Option<usize>,
    pub models_error: Option<String>,
    /// Config keys newly added from `/models`.
    #[serde(default)]
    pub new_models: Vec<String>,
    /// Existing config models still returned by `/models`.
    #[serde(default)]
    pub kept_models: usize,
    /// Config models not returned by `/models` (kept in config, marked delisted).
    #[serde(default)]
    pub delisted_models: Vec<String>,
    /// Previously delisted models that returned to `/models`.
    #[serde(default)]
    pub recovered_models: Vec<String>,
    pub models_synced: bool,
    pub added_models: usize,
    pub sync_error: Option<String>,
    pub waited_for_guard: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRetestEvent {
    pub config_path: String,
    pub provider_id: String,
    pub phase: String,
    pub done: usize,
    pub total: usize,
    pub finished: bool,
    pub error: Option<String>,
    pub report: Option<ProviderRetestReport>,
}

pub type RetestSink = Arc<dyn Fn(ProviderRetestEvent) + Send + Sync>;

struct CheckTarget {
    base: String,
    auth_style: String,
    api_key: Option<String>,
    auth_source: String,
    config_models: Vec<(String, String, bool)>,
}

fn check_target(config_path: &Path, provider_id: &str) -> Result<CheckTarget, String> {
    let (base_url, auth_style) = provider_endpoint(config_path, provider_id)?;
    let base = crate::probe::normalize_base_url(&base_url);
    if base.is_empty() {
        return Err("Base URL 为空".into());
    }
    let credential = resolve_for_provider(config_path, provider_id);
    let (api_key, auth_source) = match &credential {
        Credential {
            secret: Some(secret),
            source,
            ..
        } => (Some(secret.clone()), source.as_str().to_string()),
        Credential {
            secret: None,
            source,
            detail: reason,
        } => {
            if reason.is_some() && source.as_str() != "none" {
                return Err(reason.clone().unwrap_or_else(|| "凭证不可用".into()));
            }
            (None, source.as_str().to_string())
        }
    };
    let config_models = config_models_with_state(config_path, provider_id)?;
    Ok(CheckTarget {
        base,
        auth_style,
        api_key,
        auth_source,
        config_models,
    })
}

fn collect_ids(provider_id: &str, models: &[ModelInfo]) -> HashSet<String> {
    let mut ids = HashSet::new();
    for info in models {
        ids.insert(info.id.clone());
        if let Some(trimmed) = info.id.strip_prefix("models/") {
            ids.insert(trimmed.to_string());
        }
        if let Some(canonical) = canonical_model_id(provider_id, &info.id) {
            ids.insert(canonical.to_string());
        }
    }
    ids
}

fn listed_in_upstream(
    provider_id: &str,
    key: &str,
    upstream: &str,
    ids: &HashSet<String>,
) -> bool {
    let mut candidates = vec![key.to_string(), upstream.to_string()];
    for value in [key, upstream] {
        if let Some(trimmed) = value.strip_prefix("models/") {
            candidates.push(trimmed.to_string());
        }
        if let Some(canonical) = canonical_model_id(provider_id, value) {
            candidates.push(canonical.to_string());
        }
    }
    candidates.iter().any(|candidate| ids.contains(candidate))
}

fn emit_error(
    on_event: &RetestSink,
    config_path: &str,
    provider_id: &str,
    message: String,
) -> Result<ProviderRetestReport, String> {
    on_event(ProviderRetestEvent {
        config_path: config_path.to_string(),
        provider_id: provider_id.to_string(),
        phase: "finished".into(),
        done: 0,
        total: 0,
        finished: true,
        error: Some(message.clone()),
        report: None,
    });
    Err(message)
}

/// 执行一次受保护的 `/models` 模型检测，并将结果同步到配置文件。
pub async fn run_provider_retest(
    config_path: &Path,
    provider_id: &str,
    on_event: RetestSink,
) -> Result<ProviderRetestReport, String> {
    let config_path_string = config_path.to_string_lossy().to_string();
    let provider_string = provider_id.to_string();
    let emit = |phase: &str, done: usize, total: usize, finished: bool, report: Option<ProviderRetestReport>| {
        on_event(ProviderRetestEvent {
            config_path: config_path_string.clone(),
            provider_id: provider_string.clone(),
            phase: phase.to_string(),
            done,
            total,
            finished,
            error: None,
            report,
        });
    };

    let waited_for_guard;
    let _guard = match probe_guard::try_acquire(config_path, provider_id) {
        Some(permit) => {
            waited_for_guard = false;
            emit("preparing", 0, 0, false, None);
            permit
        }
        None => {
            waited_for_guard = true;
            emit("queued", 0, 0, false, None);
            probe_guard::acquire(config_path, provider_id).await
        }
    };

    let started = Instant::now();
    let target = match check_target(config_path, provider_id) {
        Ok(target) => target,
        Err(error) => return emit_error(&on_event, &config_path_string, &provider_string, error),
    };
    emit("models", 0, 0, false, None);

    let listed_result = fetch_models(
        &target.base,
        &target.auth_style,
        target.api_key.as_deref(),
    )
    .await;

    let (models_ok, fetched_models, models_error) = match listed_result {
        Ok(models) => (true, models, None),
        Err(error) => (false, Vec::new(), Some(error)),
    };

    let mut models_synced = false;
    let mut added_models = 0usize;
    let mut sync_error: Option<String> = None;
    let mut new_model_keys: HashSet<String> = HashSet::new();

    if models_ok {
        let existing: HashSet<String> = target
            .config_models
            .iter()
            .map(|(key, _, _)| key.clone())
            .collect();
        for info in &fetched_models {
            let key = canonical_model_id(provider_id, &info.id)
                .unwrap_or(&info.id)
                .to_string();
            if !existing.contains(&key) && !existing.contains(&info.id) {
                new_model_keys.insert(key);
            }
        }
        if !fetched_models.is_empty() {
            match apply_models(config_path, provider_id, &fetched_models) {
                Ok(added) => {
                    models_synced = true;
                    added_models = added;
                    let _ = crate::catalog::merge_models(provider_id, &fetched_models);
                }
                Err(error) => sync_error = Some(error),
            }
        } else {
            models_synced = true;
        }
    }

    let mut report = ProviderRetestReport {
        config_path: config_path_string.clone(),
        provider_id: provider_string.clone(),
        endpoint: target.base.clone(),
        auth_source: target.auth_source.clone(),
        checked_at: now_secs(),
        duration_ms: started.elapsed().as_millis() as u64,
        total: target.config_models.len(),
        models_ok,
        models_count: models_ok.then_some(fetched_models.len()),
        models_error,
        new_models: Vec::new(),
        kept_models: 0,
        delisted_models: Vec::new(),
        recovered_models: Vec::new(),
        models_synced,
        added_models,
        sync_error,
        waited_for_guard,
    };

    if models_ok {
        let upstream_ids = collect_ids(provider_id, &fetched_models);
        let delisted_before = delisted_model_keys(config_path, provider_id).unwrap_or_default();
        let after = config_models_with_state(config_path, provider_id).unwrap_or_default();
        let mut updates: Vec<ModelRelayUpdate> = Vec::new();
        for (key, upstream, _disabled) in &after {
            let present = listed_in_upstream(provider_id, key, upstream, &upstream_ids);
            let is_new = new_model_keys.contains(key);
            let recovered = present && delisted_before.contains(key);
            if is_new {
                report.new_models.push(key.clone());
            } else if present {
                report.kept_models += 1;
            }
            if !present {
                report.delisted_models.push(key.clone());
            }
            if recovered {
                report.recovered_models.push(key.clone());
            }
            updates.push(ModelRelayUpdate {
                model_id: key.clone(),
                delisted: Some(!present),
                auto_imported: None,
                new_model: Some(is_new),
                retest: None,
            });
        }
        report.total = after.len();
        if let Err(err) = update_model_relay_meta(config_path, provider_id, &updates) {
            if report.sync_error.is_none() {
                report.sync_error = Some(format!("写入模型状态失败：{err}"));
            }
            eprintln!("relay: write model check metadata failed: {err}");
        }
    }

    report.duration_ms = started.elapsed().as_millis() as u64;
    if let Err(err) = save_provider_retest(&report) {
        eprintln!("relay: save provider retest report failed: {err}");
    }
    emit(
        "finished",
        report.total,
        report.total,
        true,
        Some(report.clone()),
    );
    Ok(report)
}

// ---------- 结果持久化 ----------

fn report_path() -> PathBuf {
    data_dir().join("provider_retests.json")
}

fn report_key(config_path: &str, provider_id: &str) -> String {
    format!("{config_path}|{provider_id}")
}

pub fn load_provider_retest(
    config_path: &Path,
    provider_id: &str,
) -> Option<ProviderRetestReport> {
    let reports: BTreeMap<String, ProviderRetestReport> = read_json(&report_path())?;
    let key = report_key(&config_path.to_string_lossy(), provider_id);
    reports.get(&key).cloned()
}

fn save_provider_retest(report: &ProviderRetestReport) -> Result<(), String> {
    let mut reports: BTreeMap<String, ProviderRetestReport> =
        read_json(&report_path()).unwrap_or_default();
    reports.insert(
        report_key(&report.config_path, &report.provider_id),
        report.clone(),
    );
    if reports.len() > MAX_REPORT_ENTRIES {
        let mut entries: Vec<(String, ProviderRetestReport)> = reports.into_iter().collect();
        entries.sort_by_key(|(_, item)| item.checked_at);
        let keep_from = entries.len().saturating_sub(MAX_REPORT_ENTRIES);
        reports = entries.into_iter().skip(keep_from).collect();
    }
    write_json(&report_path(), &reports)
}
