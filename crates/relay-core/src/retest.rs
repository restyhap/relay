//! 厂商真实可用性验证任务。
//!
//! 与旧的 `/models` 连通性探测不同，这里会对每个已启用模型发送一次极小的
//! 真实对话请求，并按“可用 / 不可用 / 未判定”分类。本次 `/models` 新发现、
//! 不在配置中的模型也会加入真实调用验证，再随列表同步写入配置（默认禁用）。
//! 任务由后端托管并持久化最新报告，界面导航或其它组件刷新不会丢掉结果；
//! 同一厂商的探测通过 `probe_guard` 串行执行，避免其它后台模块并发请求导致
//! 限流误判。
//!
//! 保护策略：
//! - 读取配置快照后只读测试，测试期间不受其它模块刷新影响；
//! - 临时错误（429/5xx/网络/超时）自动重试，重试后仍无法确认记为“未判定”；
//! - 测试结束后才把 `/models` 发现的新模型同步回配置（默认禁用），不改变
//!   原有启用选择。

use crate::probe::{
    config_models_with_state, fetch_models, probe_model_use_once, provider_endpoint,
    UseOutcome,
};
use crate::probe_guard;
use crate::provider::{apply_models, canonical_model_id};
use crate::secrets::{resolve_for_provider, Credential};
use crate::store::{data_dir, now_secs, read_json, write_json};
use crate::types::ModelInfo;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const RETEST_ATTEMPTS: u32 = 3;
const RETEST_TIMEOUT_SECS: u64 = 60;
const MAX_REPORT_ENTRIES: usize = 200;

fn default_origin() -> String {
    "enabled".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRetestCheck {
    pub model: String,
    pub upstream: String,
    pub status: String,
    pub http_status: Option<u16>,
    pub latency_ms: u64,
    pub attempts: u32,
    pub detail: Option<String>,
    /// `/models` 是否列出该模型；列表拉取失败时为 None。
    pub listed: Option<bool>,
    /// `enabled`：测试时配置里已启用的模型；`new`：本次从 `/models` 新发现并同步的模型。
    #[serde(default = "default_origin")]
    pub origin: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRetestReport {
    pub config_path: String,
    pub provider_id: String,
    pub endpoint: String,
    pub auth_source: String,
    pub checked_at: u64,
    pub duration_ms: u64,
    pub total: usize,
    pub usable: usize,
    pub unusable: usize,
    pub inconclusive: usize,
    /// 历史已禁用且不在本次新增范围内的模型数量（不发起真实调用）。
    pub skipped_disabled: usize,
    pub models_ok: bool,
    pub models_count: Option<usize>,
    pub models_error: Option<String>,
    pub models: Vec<ModelRetestCheck>,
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
    pub last_model: Option<String>,
    pub last_status: Option<String>,
    /// 单个模型完成后的结果，前端可立刻写入对应表格行。
    pub check: Option<ModelRetestCheck>,
    pub finished: bool,
    pub error: Option<String>,
    pub report: Option<ProviderRetestReport>,
}

pub type RetestSink = Arc<dyn Fn(ProviderRetestEvent) + Send + Sync>;

struct RetestTarget {
    base: String,
    auth_style: String,
    api_key: Option<String>,
    auth_source: String,
    config_models: Vec<(String, String, bool)>,
}

#[derive(Debug, Clone)]
struct RetestCandidate {
    model: String,
    upstream: String,
    origin: &'static str,
}

fn retest_target(config_path: &Path, provider_id: &str) -> Result<RetestTarget, String> {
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
    Ok(RetestTarget {
        base,
        auth_style,
        api_key,
        auth_source,
        config_models,
    })
}

fn plan_candidates(
    provider_id: &str,
    config_models: &[(String, String, bool)],
    fetched: &[ModelInfo],
    candidate_keys: &HashSet<String>,
) -> (Vec<RetestCandidate>, usize) {
    let existing_keys: HashSet<String> = config_models
        .iter()
        .map(|(key, _, _)| key.clone())
        .collect();
    let mut skipped_disabled = 0usize;
    let mut candidates: Vec<RetestCandidate> = Vec::new();
    for (key, upstream, disabled) in config_models {
        let catalog_key = format!("{provider_id}/{key}");
        let is_candidate = candidate_keys.contains(&catalog_key) || candidate_keys.contains(key);
        if *disabled && !is_candidate {
            skipped_disabled += 1;
            continue;
        }
        candidates.push(RetestCandidate {
            model: key.clone(),
            upstream: upstream.clone(),
            // 目录中标记为 candidate 的新发现模型即使已同步为 disabled，也仍需实测。
            origin: if *disabled { "new" } else { "enabled" },
        });
    }
    let mut seen_new: HashSet<String> = HashSet::new();
    for info in fetched {
        let key = canonical_model_id(provider_id, &info.id)
            .unwrap_or(&info.id)
            .to_string();
        // 与 apply_models 保持一致：规范 id 已存在，或旧别名条目已存在，都不算新增。
        if existing_keys.contains(&key) || existing_keys.contains(&info.id) {
            continue;
        }
        if !seen_new.insert(key.clone()) {
            continue;
        }
        candidates.push(RetestCandidate {
            model: key,
            upstream: info.id.clone(),
            origin: "new",
        });
    }
    (candidates, skipped_disabled)
}

fn retry_delay(attempt: u32) -> Duration {
    match attempt {
        1 => Duration::from_secs(2),
        _ => Duration::from_secs(5),
    }
}

fn listed_in_upstream(
    provider_id: &str,
    model_key: &str,
    upstream: &str,
    ids: &HashSet<String>,
) -> bool {
    let mut candidates = vec![model_key.to_string(), upstream.to_string()];
    for value in [model_key, upstream] {
        if let Some(trimmed) = value.strip_prefix("models/") {
            candidates.push(trimmed.to_string());
        }
        if let Some(canonical) = canonical_model_id(provider_id, value) {
            candidates.push(canonical.to_string());
        }
    }
    candidates.iter().any(|candidate| ids.contains(candidate))
}

async fn probe_with_retries(
    client: &reqwest::Client,
    target: &RetestTarget,
    candidate: &RetestCandidate,
    listed: Option<bool>,
) -> ModelRetestCheck {
    let started = Instant::now();
    let mut attempts = 0u32;
    loop {
        attempts += 1;
        let attempt = probe_model_use_once(
            client,
            &target.base,
            &target.auth_style,
            target.api_key.as_deref(),
            &candidate.upstream,
        )
        .await;
        let http_status = attempt.http_status;
        let mut detail = attempt.detail;
        let status = match attempt.outcome {
            UseOutcome::Usable => Some("usable"),
            UseOutcome::Unusable => Some("unusable"),
            UseOutcome::Inconclusive => Some("inconclusive"),
            UseOutcome::Retryable => {
                if attempts >= RETEST_ATTEMPTS {
                    let base = detail.take().unwrap_or_else(|| "临时错误".to_string());
                    detail = Some(format!("{attempts} 次尝试均未确认：{base}"));
                    Some("inconclusive")
                } else {
                    tokio::time::sleep(retry_delay(attempts)).await;
                    None
                }
            }
        };
        if let Some(status) = status {
            return ModelRetestCheck {
                model: candidate.model.clone(),
                upstream: candidate.upstream.clone(),
                status: status.to_string(),
                http_status,
                latency_ms: started.elapsed().as_millis() as u64,
                attempts,
                detail,
                listed,
                origin: candidate.origin.to_string(),
            };
        }
    }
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
        last_model: None,
        last_status: None,
        check: None,
        finished: true,
        error: Some(message.clone()),
        report: None,
    });
    Err(message)
}

/// 执行一次受保护的厂商真实可用性验证，期间持续通过 `on_event` 上报进度。
pub async fn run_provider_retest(
    config_path: &Path,
    provider_id: &str,
    on_event: RetestSink,
) -> Result<ProviderRetestReport, String> {
    let config_path_string = config_path.to_string_lossy().to_string();
    let provider_string = provider_id.to_string();
    let emit = |phase: &str,
                done: usize,
                total: usize,
                last_model: Option<String>,
                last_status: Option<String>,
                check: Option<ModelRetestCheck>| {
        on_event(ProviderRetestEvent {
            config_path: config_path_string.clone(),
            provider_id: provider_string.clone(),
            phase: phase.to_string(),
            done,
            total,
            last_model,
            last_status,
            check,
            finished: false,
            error: None,
            report: None,
        });
    };

    let waited_for_guard;
    let _guard = match probe_guard::try_acquire(config_path, provider_id) {
        Some(permit) => {
            waited_for_guard = false;
            emit("preparing", 0, 0, None, None, None);
            permit
        }
        None => {
            waited_for_guard = true;
            emit("queued", 0, 0, None, None, None);
            probe_guard::acquire(config_path, provider_id).await
        }
    };

    let started = Instant::now();
    let target = match retest_target(config_path, provider_id) {
        Ok(target) => target,
        Err(error) => return emit_error(&on_event, &config_path_string, &provider_string, error),
    };
    emit("models", 0, 0, None, None, None);

    let list_result =
        fetch_models(&target.base, &target.auth_style, target.api_key.as_deref()).await;
    let (models_ok, fetched_models, upstream_ids, models_error) = match list_result {
        Ok(models) => {
            let mut ids = HashSet::new();
            for info in &models {
                collect_model_ids(provider_id, &info.id, &mut ids);
            }
            (true, models, ids, None)
        }
        Err(error) => (false, Vec::new(), HashSet::new(), Some(error)),
    };
    let models_count = models_ok.then_some(fetched_models.len());
    let candidate_keys: HashSet<String> = crate::catalog::load_catalog()
        .models
        .into_iter()
        .filter(|model| model.lifecycle == "candidate")
        .map(|model| model.key)
        .collect();
    let (candidates, skipped_disabled) = plan_candidates(
        provider_id,
        &target.config_models,
        &fetched_models,
        &candidate_keys,
    );
    let total = candidates.len();
    emit("models", 0, total, None, None, None);

    let client = match reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(RETEST_TIMEOUT_SECS))
        .user_agent(concat!("relay/", env!("CARGO_PKG_VERSION")))
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            return emit_error(
                &on_event,
                &config_path_string,
                &provider_string,
                format!("创建 HTTP 客户端失败：{err}"),
            )
        }
    };

    let mut checks: Vec<ModelRetestCheck> = Vec::with_capacity(total);
    let mut counts = (0usize, 0usize, 0usize);
    for (index, candidate) in candidates.iter().enumerate() {
        emit(
            "probing",
            index,
            total,
            Some(candidate.model.clone()),
            None,
            None,
        );
        let listed = models_ok.then(|| {
            listed_in_upstream(
                provider_id,
                &candidate.model,
                &candidate.upstream,
                &upstream_ids,
            )
        });
        let once = probe_with_retries(&client, &target, candidate, listed).await;
        match once.status.as_str() {
            "usable" => counts.0 += 1,
            "unusable" => counts.1 += 1,
            _ => counts.2 += 1,
        }
        let status = once.status.clone();
        let completed = once.clone();
        checks.push(once);
        emit(
            "probing",
            index + 1,
            total,
            Some(candidate.model.clone()),
            Some(status),
            Some(completed),
        );
    }

    let mut models_synced = false;
    let mut added_models = 0usize;
    let mut sync_error = None;
    if models_ok && !fetched_models.is_empty() {
        match apply_models(config_path, provider_id, &fetched_models) {
            Ok(added) => {
                models_synced = true;
                added_models = added;
                let _ = crate::catalog::merge_models(provider_id, &fetched_models);
            }
            Err(error) => sync_error = Some(error),
        }
    }

    if models_ok {
        sync_catalog_after_retest(provider_id, &checks);
    }

    let report = ProviderRetestReport {
        config_path: config_path_string.clone(),
        provider_id: provider_string.clone(),
        endpoint: target.base.clone(),
        auth_source: target.auth_source.clone(),
        checked_at: now_secs(),
        duration_ms: started.elapsed().as_millis() as u64,
        total,
        usable: counts.0,
        unusable: counts.1,
        inconclusive: counts.2,
        skipped_disabled,
        models_ok,
        models_count,
        models_error,
        models: checks,
        models_synced,
        added_models,
        sync_error,
        waited_for_guard,
    };
    if let Err(err) = save_provider_retest(&report) {
        eprintln!("relay: save provider retest report failed: {err}");
    }
    on_event(ProviderRetestEvent {
        config_path: config_path_string,
        provider_id: provider_string,
        phase: "finished".into(),
        done: total,
        total,
        last_model: None,
        last_status: None,
        check: None,
        finished: true,
        error: None,
        report: Some(report.clone()),
    });
    Ok(report)
}

/// 将本次 /models 结果同步到模型目录生命周期：
/// 列出的模型恢复 available；未列出的按端点缺失推进 suspect/delisted。
fn sync_catalog_after_retest(provider_id: &str, checks: &[ModelRetestCheck]) {
    let confirm_misses = crate::settings::load_settings()
        .lifecycle
        .confirm_misses
        .max(1);
    let now = now_secs();
    let _guard = crate::catalog::lock();
    let mut catalog = crate::catalog::load_catalog();
    let mut changed = false;
    for check in checks {
        let Some(listed) = check.listed else {
            continue;
        };
        let key = format!("{provider_id}/{}", check.model);
        let Some(model) = catalog.models.iter_mut().find(|model| {
            model.key == key
                || (model.provider == provider_id && model.model_id == check.model)
        }) else {
            continue;
        };
        if listed {
            crate::lifecycle::mark_available(model, now, "endpoint");
        } else {
            crate::lifecycle::mark_missing(model, now, "endpoint", confirm_misses);
        }
        changed = true;
    }
    if changed {
        catalog.updated_at = Some(now);
        if let Err(err) = crate::catalog::save_catalog(&catalog) {
            eprintln!("relay: retest catalog sync failed: {err}");
        }
    }
}

fn collect_model_ids(provider_id: &str, id: &str, out: &mut HashSet<String>) {
    out.insert(id.to_string());
    if let Some(trimmed) = id.strip_prefix("models/") {
        out.insert(trimmed.to_string());
    }
    if let Some(canonical) = canonical_model_id(provider_id, id) {
        out.insert(canonical.to_string());
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_listed_models_with_aliases() {
        let mut ids = HashSet::new();
        collect_model_ids("acme", "models/good", &mut ids);
        assert!(listed_in_upstream("acme", "good", "good", &ids));
        assert!(listed_in_upstream("acme", "models/good", "good", &ids));
        assert!(!listed_in_upstream("acme", "missing", "missing", &ids));
    }

    #[test]
    fn plans_enabled_and_new_models_only() {
        let config = vec![
            ("good".to_string(), "good".to_string(), false),
            ("off".to_string(), "off".to_string(), true),
            ("newly".to_string(), "newly".to_string(), true),
        ];
        let fetched = vec![
            ModelInfo {
                id: "good".into(),
                ..Default::default()
            },
            ModelInfo {
                id: "newly".into(),
                ..Default::default()
            },
            ModelInfo {
                id: "fresh".into(),
                ..Default::default()
            },
            ModelInfo {
                id: "fresh".into(),
                ..Default::default()
            },
        ];
        let mut candidate_keys = HashSet::new();
        candidate_keys.insert("acme/newly".to_string());
        let (candidates, disabled) =
            plan_candidates("acme", &config, &fetched, &candidate_keys);
        assert_eq!(disabled, 1);
        assert_eq!(candidates.len(), 3);
        assert_eq!(candidates[0].model, "good");
        assert_eq!(candidates[0].origin, "enabled");
        assert_eq!(candidates[1].model, "newly");
        assert_eq!(candidates[1].origin, "new");
        assert_eq!(candidates[2].model, "fresh");
        assert_eq!(candidates[2].origin, "new");
    }

    #[test]
    fn uses_retry_backoff_for_transient_errors() {
        assert_eq!(retry_delay(1), Duration::from_secs(2));
        assert_eq!(retry_delay(2), Duration::from_secs(5));
    }
}
