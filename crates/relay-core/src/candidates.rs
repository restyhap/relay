//! 概览「新增候选」的批量引入与自动激活确认。
//!
//! 批量引入规则：
//! - 免费且分级为旗舰（`tier=flagship`、明确 0 价格、支持工具）的候选：
//!   自动激活写入对应厂商队列，并在该模型配置条目的 `__relay.autoImported`
//!   落盘待查看标记；
//! - 其余候选：完成引入并转为 `available`，配置保持原样（通常为禁用）；
//! - 点击「查看」后清除配置中的 `autoImported` 标记，状态与普通已启用一致。
//!
//! 配置文件的 `__relay` 元数据是唯一状态源，catalog / availability 只做派生展示。

use crate::catalog::{self, CatalogModel};
use crate::lifecycle;
use crate::provider::{
    auto_imported_model_keys, enable_model, update_model_relay_meta, ModelRelayUpdate,
};
use crate::store::now_secs;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateTarget {
    pub config_path: String,
    pub provider: String,
    pub model_id: String,
    pub key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateImportOutcome {
    pub imported_keys: Vec<String>,
    pub auto_activated_keys: Vec<String>,
}

fn is_free_flagship(model: &CatalogModel) -> bool {
    model.tier.as_deref() == Some("flagship")
        && model.tools != Some(false)
        && matches!(model.cost_input, Some(value) if value == 0.0)
        && matches!(model.cost_output, Some(value) if value == 0.0)
}

fn config_model_key(catalog_key: &str) -> String {
    catalog_key
        .split_once('/')
        .map(|(_, model)| model.to_string())
        .unwrap_or_else(|| catalog_key.to_string())
}

/// 批量引入候选；只处理仍处于 `candidate` 生命周期的条目。
pub fn import_candidates(
    targets: &[CandidateTarget],
) -> Result<CandidateImportOutcome, String> {
    let mut outcome = CandidateImportOutcome {
        imported_keys: Vec::new(),
        auto_activated_keys: Vec::new(),
    };
    if targets.is_empty() {
        return Ok(outcome);
    }
    let _guard = catalog::lock();
    let mut catalog = catalog::load_catalog();
    for target in targets {
        let plan = catalog
            .models
            .iter()
            .find(|model| {
                model.key == target.key
                    || (model.provider == target.provider && model.model_id == target.model_id)
            })
            .filter(|model| {
                model.key == target.key && lifecycle::state_of(model) == lifecycle::CANDIDATE
            })
            .map(|model| {
                (
                    model.provider.clone(),
                    model.model_id.clone(),
                    is_free_flagship(model),
                )
            });
        let Some((provider, config_key, auto_activate)) = plan else {
            continue;
        };
        let config_path = Path::new(&target.config_path);
        if auto_activate {
            enable_model(config_path, &provider, &target.model_id)?;
            update_model_relay_meta(
                config_path,
                &provider,
                &[ModelRelayUpdate {
                    model_id: target.model_id.clone(),
                    delisted: None,
                    auto_imported: Some(true),
                            new_model: None,
                    billing: None,
                    retest: None,
                }],
            )?;
        }
        if let Some(model) = catalog.models.iter_mut().find(|model| model.key == target.key) {
            if auto_activate {
                model.disabled = false;
                outcome.auto_activated_keys.push(model.key.clone());
            } else {
                model.lifecycle = lifecycle::AVAILABLE.into();
                model.status = "available".into();
            }
            outcome.imported_keys.push(model.key.clone());
        }
        let _ = (config_key, auto_activate);
    }
    if !outcome.imported_keys.is_empty() {
        catalog.updated_at = Some(now_secs());
        catalog::save_catalog(&catalog)?;
        let imported: std::collections::HashSet<&str> = outcome
            .imported_keys
            .iter()
            .map(String::as_str)
            .collect();
        let auto: std::collections::HashSet<&str> = outcome
            .auto_activated_keys
            .iter()
            .map(String::as_str)
            .collect();
        let mut report = crate::availability::load_report();
        if !report.candidates.is_empty() {
            report.candidates.retain(|candidate| {
                !imported.contains(candidate.key.as_str()) || auto.contains(candidate.key.as_str())
            });
            for candidate in &mut report.candidates {
                if auto.contains(candidate.key.as_str()) {
                    candidate.enabled = true;
                    candidate.auto_imported = true;
                }
            }
            crate::availability::save_report(&report);
        }
    }
    Ok(outcome)
}

/// 标记用户已经「查看」自动激活候选；配置中的待查看标记清零。
pub fn review_candidate(config_path: &Path, key: &str) -> Result<bool, String> {
    let provider = key
        .split_once('/')
        .map(|(provider, _)| provider.to_string())
        .ok_or_else(|| format!("无效候选标识 `{key}`"))?;
    let model_id = config_model_key(key);
    let flagged = auto_imported_model_keys(config_path, &provider)?;
    if !flagged.contains(&model_id) {
        return Ok(false);
    }
    update_model_relay_meta(
        config_path,
        &provider,
        &[ModelRelayUpdate {
            model_id,
            delisted: None,
            auto_imported: Some(false),
                            new_model: None,
            billing: None,
            retest: None,
        }],
    )?;
    let mut report = crate::availability::load_report();
    if let Some(candidate) = report.candidates.iter_mut().find(|item| item.key == key) {
        candidate.auto_imported = false;
        candidate.enabled = true;
        crate::availability::save_report(&report);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_free_flagship_only() {
        let free = CatalogModel {
            tier: Some("flagship".into()),
            tools: Some(true),
            cost_input: Some(0.0),
            cost_output: Some(0.0),
            ..Default::default()
        };
        assert!(is_free_flagship(&free));
        let paid = CatalogModel {
            cost_output: Some(1.0),
            ..free.clone()
        };
        assert!(!is_free_flagship(&paid));
        let standard = CatalogModel {
            tier: Some("standard".into()),
            ..free.clone()
        };
        assert!(!is_free_flagship(&standard));
    }
}
