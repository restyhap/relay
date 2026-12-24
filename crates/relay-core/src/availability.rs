//! 模型可用性检查：配置里启用的模型是否仍在厂商目录中，并推进生命周期状态。
//!
//! 判定来源有两种：
//! - 有 `settings.baseURL` 的厂商：实时 `GET {baseURL}/models`（需要凭证）；
//! - 内置厂商：比对 models.dev 目录（OpenCode 内置目录的来源）。
//!
//! 证据分级：
//! - `endpoint` 缺失连续确认达到阈值（默认 2 次，间隔 ≥ 5h）→ `delisted`；
//! - `catalog` 缺失只到 `suspect`，绝不自动禁用；
//! - 拉取失败/缺凭证/无权限只记 `error`，不改变生命周期；
//! - 运行时 `not_found` 由网关写入 `suspect`，调度器触发复核。
//!
//! 结果缓存到 `model-availability.json`，前端先读缓存、再在启动时后台重跑。

use crate::catalog::{self, CatalogModel};
use crate::chains;
use crate::lifecycle;
use crate::modelsdev;
use crate::probe::{fetch_models, provider_endpoint};
use crate::provider::{canonical_model_id, update_model_relay_meta, ModelRelayUpdate};
use crate::scoring;
use crate::secrets::resolve_for_provider;
use crate::settings::load_settings;
use crate::store::{data_dir, now_secs, read_json, write_json};
use crate::types::{ConfigSummary, ModelInfo};
use futures_util::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

/// 并行探测的厂商数上限，避免同时打到 10+ 个端点。
const CONCURRENCY: usize = 4;
/// 运行时候选变成 suspect 后，至少等多久才触发一次复核。
const RUNTIME_RECHECK_DELAY_SECS: u64 = 30;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MissingModel {
    /// 配置里的模型 key；禁用时写回的就是它。
    pub model: String,
    /// 上游实际 model id（可能来自 `modelID`）。
    pub upstream_id: String,
    pub name: Option<String>,
    /// endpoint：厂商 `/models` 没返回；catalog：models.dev 目录没有。
    pub reason: String,
    /// suspect | delisted
    #[serde(default)]
    pub lifecycle: String,
    /// 已连续确认缺失的次数。
    #[serde(default)]
    pub confirmations: u32,
    #[serde(default)]
    pub missing_since: Option<u64>,
    /// 疑似继任/更名模型（`provider/model`）。
    #[serde(default)]
    pub replacement: Option<String>,
    /// P0（默认模型/链路首步）| P1（链路中间步骤）| P2（不在链路）
    #[serde(default)]
    pub severity: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAvailability {
    pub config_path: String,
    pub scope: String,
    pub provider: String,
    /// endpoint | catalog
    pub source: String,
    /// 厂商侧返回的模型数量。
    pub upstream_count: usize,
    /// 本次比对的已启用模型数量。
    pub checked: usize,
    pub missing: Vec<MissingModel>,
    /// 探测失败原因；有值时 `missing` 为空。
    pub error: Option<String>,
}

/// 新发现、等待用户启用或评测的模型候选。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NewCandidate {
    pub key: String,
    pub provider: String,
    pub model_id: String,
    pub name: Option<String>,
    /// flagship | standard | small
    pub tier: String,
    #[serde(default)]
    pub context: Option<u64>,
    #[serde(default)]
    pub output: Option<u64>,
    #[serde(default)]
    pub cost_input: Option<f64>,
    #[serde(default)]
    pub cost_output: Option<f64>,
    #[serde(default)]
    pub tools: Option<bool>,
    #[serde(default)]
    pub first_seen: Option<u64>,
    /// 是否已启用（免费模型按策略自动启用）。
    #[serde(default)]
    pub enabled: bool,
    /// 批量引入后自动激活、尚未点击查看的候选。
    #[serde(default)]
    pub auto_imported: bool,
}

/// 链路里无法路由的步骤（引用缺失/已禁用/已下架）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ChainIssue {
    pub chain_id: String,
    pub chain_name: String,
    pub step: String,
    /// missing | disabled | delisted | suspect | archived
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AvailabilityReport {
    pub checked_at: Option<u64>,
    pub providers: Vec<ProviderAvailability>,
    /// 链路里引用但当前不可路由的步骤。
    pub chain_issues: Vec<ChainIssue>,
    /// 新模型候选池。
    pub candidates: Vec<NewCandidate>,
    /// 本次自动禁用的模型（`provider/model`）。
    pub auto_disabled: Vec<String>,
    /// 本次从 suspect/delisted 恢复的模型（`provider/model`）：需让网关刷新路由表。
    #[serde(default)]
    pub recovered: Vec<String>,
}

impl AvailabilityReport {
    pub fn missing_total(&self) -> usize {
        self.providers.iter().map(|item| item.missing.len()).sum()
    }
}

fn report_path() -> PathBuf {
    data_dir().join("model-availability.json")
}

pub fn load_report() -> AvailabilityReport {
    read_json(&report_path()).unwrap_or_default()
}

pub(crate) fn save_report(report: &AvailabilityReport) {
    if let Err(err) = write_json(&report_path(), report) {
        eprintln!("relay: 保存模型可用性结果失败：{err}");
    }
}

struct Job {
    config_path: PathBuf,
    scope: String,
    provider: String,
    /// 已启用模型：(配置 key, modelID, name)
    enabled: Vec<(String, Option<String>, Option<String>)>,
    /// 配置里出现过的所有模型 key（含禁用），用于判断“新模型”与更名。
    all_ids: HashSet<String>,
}

/// 收集需要检查的厂商。`relay` 本地网关跳过；没有启用模型但有模型块的厂商
/// 在开启自动发现时也会扫描（只用于发现新模型，不产生可用性行）。
fn jobs(configs: &[ConfigSummary], include_discovery: bool) -> Vec<Job> {
    let mut out = Vec::new();
    for config in configs {
        if !config.file.exists || config.parse_error.is_some() {
            continue;
        }
        for provider in &config.providers {
            if provider.id == "relay" {
                continue;
            }
            let enabled: Vec<(String, Option<String>, Option<String>)> = provider
                .models
                .iter()
                .filter(|model| !model.disabled)
                .map(|model| (model.id.clone(), model.model_id.clone(), model.name.clone()))
                .collect();
            let all_ids: HashSet<String> = provider.models.iter().map(|m| m.id.clone()).collect();
            if enabled.is_empty() && !(include_discovery && !all_ids.is_empty()) {
                continue;
            }
            out.push(Job {
                config_path: PathBuf::from(&config.file.path),
                scope: config.file.scope.label().to_string(),
                provider: provider.id.clone(),
                enabled,
                all_ids,
            });
        }
    }
    out
}

/// 把上游 id 集合展开成 `{原始 id, 规范 id}`，让别名模型不会误报。
fn upstream_set(provider: &str, ids: impl IntoIterator<Item = String>) -> HashSet<String> {
    let mut set = HashSet::new();
    for id in ids {
        if let Some(canonical) = canonical_model_id(provider, &id) {
            set.insert(canonical.to_string());
        }
        set.insert(id);
    }
    set
}

/// 配置里的模型是否仍在上游列表中。
///
/// 同时比较配置 key、`modelID` 与两者的规范形式，覆盖“key 是规范名、
/// 上游仍用别名”的情况。
fn is_present(
    provider: &str,
    key: &str,
    upstream_id: Option<&str>,
    upstream: &HashSet<String>,
) -> bool {
    if upstream.contains(key) {
        return true;
    }
    if let Some(upstream_id) = upstream_id {
        if upstream.contains(upstream_id) {
            return true;
        }
    }
    if let Some(canonical) = canonical_model_id(provider, key) {
        if upstream.contains(canonical) {
            return true;
        }
    }
    if let Some(upstream_id) = upstream_id {
        if let Some(canonical) = canonical_model_id(provider, upstream_id) {
            if upstream.contains(canonical) {
                return true;
            }
        }
    }
    false
}

async fn fetch_for_job(job: &Job) -> (Result<Vec<ModelInfo>, String>, &'static str) {
    let Some(_probe_permit) = crate::probe_guard::try_acquire(&job.config_path, &job.provider) else {
        return (
            Err("该厂商正在进行真实可用性测试（重新测试），本轮跳过列表探测".into()),
            "endpoint",
        );
    };
    match provider_endpoint(&job.config_path, &job.provider) {
        Ok((base_url, auth_style)) => {
            let key = resolve_for_provider(&job.config_path, &job.provider).secret;
            let result = fetch_models(&base_url, &auth_style, key.as_deref()).await;
            (result, "endpoint")
        }
        // 内置厂商没有 baseURL，回落到 models.dev（OpenCode 内置目录来源）。
        Err(_) => {
            let result = modelsdev::provider_models(&job.provider).await;
            (result, "catalog")
        }
    }
}

fn display_id(provider: &str, id: &str) -> String {
    canonical_model_id(provider, id)
        .unwrap_or(id)
        .to_string()
}

/// 取模型 id 的“族”前缀：`deepseek-v4.1-flash` → `deepseek`。
fn family_of(id: &str) -> Option<String> {
    let base = id.split(':').next().unwrap_or(id).to_lowercase();
    let token = base
        .split(['-', '/', '_'])
        .next()
        .unwrap_or_default()
        .to_string();
    if token.len() >= 3 {
        Some(token)
    } else {
        None
    }
}

/// 疑似继任/更名：同厂商、同族、未被配置引用、价格相近的新模型。
/// 仅作为提示（避免把“改名”误报成“下架”），不会自动改配置。
fn find_replacement(
    provider: &str,
    old: &CatalogModel,
    models: &[ModelInfo],
    config_ids: &HashSet<String>,
) -> Option<String> {
    let family = family_of(&old.model_id)?;
    let mut best: Option<(u64, String)> = None;
    for info in models {
        let display = display_id(provider, &info.id);
        if config_ids.contains(&display) || config_ids.contains(&info.id) || display == old.model_id {
            continue;
        }
        if family_of(&display).as_deref() != Some(family.as_str()) {
            continue;
        }
        let price_ok = match (old.cost_input, info.cost_input) {
            (Some(a), Some(b)) if a > 0.0 && b > 0.0 => {
                let ratio = b / a;
                (0.5..=2.0).contains(&ratio)
            }
            _ => true,
        };
        if !price_ok {
            continue;
        }
        let score = info.release_date.unwrap_or(0);
        if best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
            best = Some((score, format!("{provider}/{display}")));
        }
    }
    best.map(|(_, key)| key)
}

struct PendingWrite {
    config_path: PathBuf,
    provider: String,
    model_id: String,
    enable: bool,
}

fn severity_for(
    key: &str,
    defaults: &HashSet<String>,
    chains: &[chains::Chain],
    disabled: bool,
) -> &'static str {
    if disabled {
        return "P2";
    }
    if defaults.contains(key) {
        return "P0";
    }
    let mut in_chain = false;
    let mut first = false;
    for chain in chains {
        if let Some(position) = chain.steps.iter().position(|step| step == key) {
            in_chain = true;
            if position == 0 || chain.steps.len() == 1 {
                first = true;
            }
        }
    }
    if first {
        "P0"
    } else if in_chain {
        "P1"
    } else {
        "P2"
    }
}

/// 检查所有配置里的已启用模型，保存并返回结果。
pub async fn check(configs: &[ConfigSummary]) -> AvailabilityReport {
    check_filtered(configs, None).await
}

/// 只复核指定厂商（运行时 not_found 触发的定向复核）。
pub async fn check_providers(
    configs: &[ConfigSummary],
    providers: &HashSet<String>,
) -> AvailabilityReport {
    check_filtered(configs, Some(providers)).await
}

async fn check_filtered(
    configs: &[ConfigSummary],
    only_providers: Option<&HashSet<String>>,
) -> AvailabilityReport {
    let settings = load_settings();
    let now = now_secs();
    let book = scoring::load_scorebook();
    let chain_store = chains::load_store();
    let chain_list = chain_store.chains.clone();
    let defaults: HashSet<String> = configs
        .iter()
        .filter_map(|config| config.default_model.clone())
        .collect();
    let mut auto_imported_keys: HashSet<String> = HashSet::new();
    for config in configs {
        for provider in &config.providers {
            for model in &provider.models {
                if model
                    .relay
                    .as_ref()
                    .is_some_and(|relay| relay.auto_imported)
                {
                    auto_imported_keys.insert(format!("{}/{}", provider.id, model.id));
                }
            }
        }
    }

    let jobs: Vec<Job> = jobs(configs, settings.lifecycle.auto_add)
        .into_iter()
        .filter(|job| {
            only_providers
                .map(|set| set.contains(&job.provider))
                .unwrap_or(true)
        })
        .collect();
    let mut fetched: Vec<(Job, Result<Vec<ModelInfo>, String>, &'static str)> = stream::iter(jobs)
        .map(|job| async move {
            let (result, source) = fetch_for_job(&job).await;
            (job, result, source)
        })
        .buffer_unordered(CONCURRENCY)
        .collect()
        .await;
    fetched.sort_by(|a, b| {
        (a.0.provider.as_str(), a.0.config_path.as_path())
            .cmp(&(b.0.provider.as_str(), b.0.config_path.as_path()))
    });

    let mut providers: Vec<ProviderAvailability> = Vec::new();
    let mut auto_disabled: Vec<String> = Vec::new();
    let mut pending: Vec<PendingWrite> = Vec::new();
    let mut relay_pending: BTreeMap<(PathBuf, String), Vec<ModelRelayUpdate>> = BTreeMap::new();
    let mut recovered: Vec<String> = Vec::new();
    let mut candidates: Vec<NewCandidate> = Vec::new();
    let mut states: BTreeMap<String, String> = BTreeMap::new();

    {
        let _guard = catalog::lock();
        let previous = catalog::load_catalog();
        let mut cat = catalog::rebuild_from_configs(previous, configs);

        for (job, result, source) in fetched {
            match result {
                Err(err) => {
                    // 拉取失败不改变生命周期；若是运行时 suspect，记一次 last_checked
                    // 作为复核退避，避免每 60s 撞同一个坏端点。
                    if !job.enabled.is_empty() {
                        for model in cat.models.iter_mut().filter(|model| {
                            model.provider == job.provider
                                && lifecycle::state_of(model) == lifecycle::SUSPECT
                                && model.evidence.as_deref() == Some("runtime")
                        }) {
                            model.last_checked = Some(now);
                        }
                        providers.push(ProviderAvailability {
                            config_path: job.config_path.to_string_lossy().to_string(),
                            scope: job.scope.clone(),
                            provider: job.provider.clone(),
                            source: source.into(),
                            upstream_count: 0,
                            checked: job.enabled.len(),
                            missing: Vec::new(),
                            error: Some(err),
                        });
                    }
                }
                Ok(models) => {
                    let upstream = upstream_set(&job.provider, models.iter().map(|m| m.id.clone()));
                    let mut missing_rows: Vec<MissingModel> = Vec::new();

                    for (key, upstream_id, name) in &job.enabled {
                        let catalog_key = format!("{}/{}", job.provider, key);
                        let present =
                            is_present(&job.provider, key, upstream_id.as_deref(), &upstream);
                        let replacement = cat
                            .models
                            .iter()
                            .find(|model| model.key == catalog_key)
                            .filter(|model| model.replacement.is_none())
                            .and_then(|model| {
                                find_replacement(&job.provider, model, &models, &job.all_ids)
                            });
                        let Some(model) = cat
                            .models
                            .iter_mut()
                            .find(|model| model.key == catalog_key)
                        else {
                            continue;
                        };
                        if present {
                            // 批量引入自动激活的免费旗舰：保持待查看的突出状态，
                            // 直到用户点击「查看」才回到普通已启用/available。
                            if auto_imported_keys.contains(&model.key) {
                                model.last_seen = Some(now);
                                model.last_checked = Some(now);
                                model.evidence = Some(source.into());
                                model.last_error = None;
                                model.missing_since = None;
                                model.confirmations = 0;
                                continue;
                            }
                            let was_problem =
                                matches!(lifecycle::state_of(model), lifecycle::SUSPECT | lifecycle::DELISTED);
                            lifecycle::mark_available(model, now, source);
                            if was_problem {
                                recovered.push(catalog_key);
                            }
                            relay_pending
                                .entry((job.config_path.clone(), job.provider.clone()))
                                .or_default()
                                .push(ModelRelayUpdate {
                                    model_id: key.clone(),
                                    delisted: Some(false),
                                    auto_imported: None,
                            new_model: None,
                                    billing: None,
                                    retest: None,
                                });
                            continue;
                        }
                        let state = lifecycle::mark_missing(
                            model,
                            now,
                            source,
                            settings.lifecycle.confirm_misses.max(1),
                        );
                        if model.replacement.is_none() {
                            model.replacement = replacement;
                        }
                        if source == "endpoint" {
                            relay_pending
                                .entry((job.config_path.clone(), job.provider.clone()))
                                .or_default()
                                .push(ModelRelayUpdate {
                                    model_id: key.clone(),
                                    delisted: Some(true),
                                    auto_imported: None,
                            new_model: None,
                                    billing: None,
                                    retest: None,
                                });
                        }
                        // 分级必须在自动禁用之前算：P0 模型被策略禁用后仍应提醒 P0。
                        let disabled_before = model.disabled;
                        if state == lifecycle::DELISTED
                            && source == "endpoint"
                            && settings.lifecycle.auto_disable
                            && !model.disabled
                        {
                            model.disabled = true;
                            pending.push(PendingWrite {
                                config_path: job.config_path.clone(),
                                provider: job.provider.clone(),
                                model_id: key.clone(),
                                enable: false,
                            });
                            auto_disabled.push(catalog_key.clone());
                        }
                        let disabled = disabled_before;
                        missing_rows.push(MissingModel {
                            model: key.clone(),
                            upstream_id: upstream_id.clone().unwrap_or_else(|| key.clone()),
                            name: name.clone(),
                            reason: source.into(),
                            lifecycle: state.clone(),
                            confirmations: model.confirmations,
                            missing_since: model.missing_since,
                            replacement: model.replacement.clone(),
                            severity: severity_for(
                                &catalog_key,
                                &defaults,
                                &chain_list,
                                disabled,
                            )
                            .to_string(),
                        });
                    }

                    // 新模型发现：只对“配置里已有 models 块”的厂商自动添加，
                    // 一律先写 disabled，再按免费策略决定是否启用。
                    if source == "endpoint"
                        && settings.lifecycle.auto_add
                        && !job.all_ids.is_empty()
                    {
                        let new_infos: Vec<ModelInfo> = models
                            .iter()
                            .filter(|info| {
                                let display = display_id(&job.provider, &info.id);
                                let known = job.all_ids.contains(&info.id)
                                    || job.all_ids.contains(&display)
                                    || job.all_ids.contains(&display_id(
                                        &job.provider,
                                        &display,
                                    ));
                                if known {
                                    return false;
                                }
                                let catalog_key = format!("{}/{}", job.provider, display);
                                !cat.models.iter().any(|model| {
                                    model.key == catalog_key
                                        && lifecycle::state_of(model) == lifecycle::ARCHIVED
                                })
                            })
                            .cloned()
                            .collect();
                        if !new_infos.is_empty() {
                            match crate::provider::apply_models(
                                &job.config_path,
                                &job.provider,
                                &new_infos,
                            ) {
                                Ok(_) => {
                                    for info in &new_infos {
                                        let display = display_id(&job.provider, &info.id);
                                        let catalog_key = format!("{}/{}", job.provider, display);
                                        let anchor =
                                            scoring::capability_anchor(&book, &display);
                                        let tier = lifecycle::classify_candidate(
                                            info,
                                            anchor.as_ref(),
                                        );
                                        let auto_free = settings.lifecycle.auto_enable == "free"
                                            && lifecycle::is_known_free(info)
                                            && info.tools != Some(false);
                                        if let Some(existing) =
                                            cat.models.iter_mut().find(|m| m.key == catalog_key)
                                        {
                                            if lifecycle::state_of(existing) != lifecycle::ARCHIVED {
                                                existing.lifecycle = lifecycle::CANDIDATE.into();
                                                existing.status = "available".into();
                                            }
                                            existing.tier = tier.map(str::to_string);
                                            existing.first_seen = existing.first_seen.or(Some(now));
                                            existing.last_checked = Some(now);
                                            existing.evidence = Some("endpoint".into());
                                            existing.context = existing.context.or(info.context);
                                            existing.output = existing.output.or(info.output);
                                            existing.cost_input = existing.cost_input.or(info.cost_input);
                                            existing.cost_output =
                                                existing.cost_output.or(info.cost_output);
                                            existing.tools = existing.tools.or(info.tools);
                                            existing.reasoning = existing.reasoning.or(info.reasoning);
                                            if auto_free && existing.disabled {
                                                existing.disabled = false;
                                                pending.push(PendingWrite {
                                                    config_path: job.config_path.clone(),
                                                    provider: job.provider.clone(),
                                                    model_id: display.clone(),
                                                    enable: true,
                                                });
                                            }
                                        } else {
                                            cat.models.push(CatalogModel {
                                                key: catalog_key,
                                                provider: job.provider.clone(),
                                                model_id: display.clone(),
                                                name: crate::provider::canonical_model_name(
                                                    &job.provider,
                                                    &display,
                                                )
                                                .map(str::to_string)
                                                .or_else(|| info.name.clone())
                                                .or_else(|| Some(display.clone())),
                                                context: info.context,
                                                output: info.output,
                                                cost_input: info.cost_input,
                                                cost_output: info.cost_output,
                                                cost_cache_read: info.cost_cache_read,
                                                tools: info.tools,
                                                reasoning: info.reasoning,
                                                disabled: !auto_free,
                                                status: "available".into(),
                                                lifecycle: lifecycle::CANDIDATE.into(),
                                                first_seen: Some(now),
                                                last_seen: Some(now),
                                                last_checked: Some(now),
                                                evidence: Some("endpoint".into()),
                                                tier: tier.map(str::to_string),
                                                source: "sync".into(),
                                                ..Default::default()
                                            });
                                            if auto_free {
                                                pending.push(PendingWrite {
                                                    config_path: job.config_path.clone(),
                                                    provider: job.provider.clone(),
                                                    model_id: display,
                                                    enable: true,
                                                });
                                            }
                                        }
                                    }
                                }
                                Err(err) => {
                                    eprintln!(
                                        "relay: 自动添加新模型失败（{} / {}）：{err}",
                                        job.provider,
                                        job.config_path.to_string_lossy()
                                    );
                                }
                            }
                        }
                    }

                    if !job.enabled.is_empty() {
                        providers.push(ProviderAvailability {
                            config_path: job.config_path.to_string_lossy().to_string(),
                            scope: job.scope.clone(),
                            provider: job.provider.clone(),
                            source: source.into(),
                            upstream_count: models.len(),
                            checked: job.enabled.len(),
                            missing: missing_rows,
                            error: None,
                        });
                    }
                }
            }
        }

        cat.updated_at = Some(now);
        cat.models.sort_by(|a, b| a.key.cmp(&b.key));
        if let Err(err) = catalog::save_catalog(&cat) {
            eprintln!("relay: 保存模型目录失败：{err}");
        }

        for model in &cat.models {
            states.insert(model.key.clone(), lifecycle::state_of(model).to_string());
            if lifecycle::state_of(model) == lifecycle::CANDIDATE {
                candidates.push(NewCandidate {
                    key: model.key.clone(),
                    provider: model.provider.clone(),
                    model_id: model.model_id.clone(),
                    name: model.name.clone(),
                    tier: model
                        .tier
                        .clone()
                        .unwrap_or_else(|| "standard".to_string()),
                    context: model.context,
                    output: model.output,
                    cost_input: model.cost_input,
                    cost_output: model.cost_output,
                    tools: model.tools,
                    first_seen: model.first_seen,
                    enabled: !model.disabled,
                    auto_imported: auto_imported_keys.contains(&model.key),
                });
            }
        }
        candidates.sort_by(|a, b| {
            let rank = |tier: &str| match tier {
                "flagship" => 0,
                "standard" => 1,
                _ => 2,
            };
            rank(&a.tier)
                .cmp(&rank(&b.tier))
                .then_with(|| b.first_seen.cmp(&a.first_seen))
                .then_with(|| a.key.cmp(&b.key))
        });
    }

    // 下架状态同步到配置文件的 `__relay.delisted`（配置是显示唯一真源）。
    for ((config_path, provider), updates) in relay_pending {
        if let Err(err) = update_model_relay_meta(&config_path, &provider, &updates) {
            eprintln!(
                "relay: 同步模型下架标记失败（{} / {}）：{err}",
                provider,
                config_path.to_string_lossy()
            );
        }
    }

    // 写回配置（禁用/启用）在 catalog 锁之外执行，避免长时间持锁。
    for write in pending {
        let result = if write.enable {
            crate::provider::enable_model(&write.config_path, &write.provider, &write.model_id)
        } else {
            crate::provider::disable_model(&write.config_path, &write.provider, &write.model_id)
        };
        if let Err(err) = result {
            eprintln!(
                "relay: 生命周期写回失败（{} / {} / {}）：{err}",
                write.provider, write.model_id, write.config_path.to_string_lossy()
            );
        }
    }
    lifecycle::forget_notices(&recovered);

    // 链路完整性：引用缺失 / 已禁用 / 已下架 / 仍待复核。
    let mut chain_issues: Vec<ChainIssue> = Vec::new();
    for chain in &chain_list {
        for step in &chain.steps {
            let Some((provider_id, model_id)) = step.split_once('/') else {
                chain_issues.push(ChainIssue {
                    chain_id: chain.id.clone(),
                    chain_name: chain.name.clone(),
                    step: step.clone(),
                    reason: "missing".into(),
                });
                continue;
            };
            let exists = configs.iter().any(|config| {
                config.providers.iter().any(|provider| {
                    provider.id == provider_id
                        && provider.models.iter().any(|model| model.id == model_id)
                })
            });
            let enabled = configs.iter().any(|config| {
                config.providers.iter().any(|provider| {
                    provider.id == provider_id
                        && provider
                            .models
                            .iter()
                            .any(|model| model.id == model_id && !model.disabled)
                })
            });
            let state = states.get(step).map(String::as_str).unwrap_or("unknown");
            let reason = if lifecycle::blocks_routing(state) {
                state.to_string()
            } else if !exists {
                "missing".to_string()
            } else if !enabled {
                "disabled".to_string()
            } else {
                continue;
            };
            if reason == "disabled" && matches!(state, lifecycle::SUSPECT | lifecycle::DELISTED) {
                // 已因下架被禁用时，原因仍显示为下架。
                chain_issues.push(ChainIssue {
                    chain_id: chain.id.clone(),
                    chain_name: chain.name.clone(),
                    step: step.clone(),
                    reason: state.to_string(),
                });
            } else {
                chain_issues.push(ChainIssue {
                    chain_id: chain.id.clone(),
                    chain_name: chain.name.clone(),
                    step: step.clone(),
                    reason,
                });
            }
        }
    }

    providers.sort_by(|a, b| {
        (a.provider.as_str(), a.config_path.as_str())
            .cmp(&(b.provider.as_str(), b.config_path.as_str()))
    });
    let report = AvailabilityReport {
        checked_at: Some(now),
        providers,
        chain_issues,
        candidates,
        auto_disabled,
        recovered,
    };
    save_report(&report);
    report
}

/// 运行时被网关标为 suspect 且尚未复核的厂商集合（调度器每 60s 调用）。
pub fn runtime_suspects() -> HashSet<String> {
    let catalog = catalog::load_catalog();
    let now = now_secs();
    catalog
        .models
        .iter()
        .filter(|model| {
            lifecycle::state_of(model) == lifecycle::SUSPECT
                && model.evidence.as_deref() == Some("runtime")
                && !model.disabled
        })
        .filter(|model| {
            let since = model.missing_since.unwrap_or(0);
            now.saturating_sub(since) >= RUNTIME_RECHECK_DELAY_SECS
                && model.last_checked.map(|t| t < since).unwrap_or(true)
        })
        .map(|model| model.provider.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_and_alias_models_are_present() {
        let upstream = upstream_set(
            "sensenova",
            ["deepseek-flash".to_string(), "glm-5".to_string()],
        );
        assert!(is_present("sensenova", "glm-5", None, &upstream));
        // 配置里用规范 key，上游仍返回别名。
        assert!(is_present(
            "sensenova",
            "deepseek-v4.1-flash",
            Some("deepseek-flash"),
            &upstream
        ));
    }

    #[test]
    fn removed_model_is_flagged() {
        let upstream = upstream_set("openrouter", ["keep".to_string()]);
        assert!(!is_present(
            "openrouter",
            "gone",
            Some("gone-upstream"),
            &upstream
        ));
    }

    #[test]
    fn family_prefix_is_stable() {
        assert_eq!(family_of("deepseek-v4.1-flash").as_deref(), Some("deepseek"));
        assert_eq!(family_of("gpt-5:batch").as_deref(), Some("gpt"));
        assert_eq!(family_of("o3"), None);
    }

    #[test]
    fn severity_prioritises_default_and_primary() {
        let defaults: HashSet<String> = ["acme/default".to_string()].into_iter().collect();
        let chain_list = vec![chains::Chain {
            id: "daily".into(),
            name: "日常".into(),
            steps: vec![
                "acme/primary".into(),
                "acme/middle".into(),
            ],
            ..Default::default()
        }];
        assert_eq!(
            severity_for("acme/default", &defaults, &chain_list, false),
            "P0"
        );
        assert_eq!(
            severity_for("acme/primary", &defaults, &chain_list, false),
            "P0"
        );
        assert_eq!(
            severity_for("acme/middle", &defaults, &chain_list, false),
            "P1"
        );
        assert_eq!(
            severity_for("acme/other", &defaults, &chain_list, false),
            "P2"
        );
        assert_eq!(
            severity_for("acme/primary", &defaults, &chain_list, true),
            "P2"
        );
    }
}
