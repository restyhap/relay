//! 免费检测：基于最新 `/models` 元数据在配置模型上标注免费。
//!
//! 不发起推理调用。只采信 `/models` 明确返回的零价格（input=0 且 output=0）；
//! 未在 `/models` 列出的配置条目跳过，不参与免费标注。

use crate::probe::{
    fetch_models, free_probe_target, FreeModelCheck, FreeModelReport,
};
use crate::provider::{canonical_model_id, mark_verified_free};
use crate::types::ModelInfo;
use serde::Serialize;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FreeCheckEvent {
    pub config_path: String,
    pub provider_id: String,
    pub done: usize,
    pub total: usize,
    pub last_model: Option<String>,
    pub last_status: Option<String>,
    pub finished: bool,
    pub cancelled: bool,
    pub error: Option<String>,
    pub report: Option<FreeModelReport>,
}

pub type ProgressSink = Arc<dyn Fn(FreeCheckEvent) + Send + Sync>;

fn check_for(model_id: &str, status: &str, cost: Option<f64>, detail: Option<String>) -> FreeModelCheck {
    FreeModelCheck {
        model_id: model_id.to_string(),
        status: status.to_string(),
        cost,
        http_status: None,
        latency_ms: 0,
        detail,
    }
}

fn matching_info<'a>(
    provider_id: &str,
    listed: &'a [ModelInfo],
    key: &str,
    upstream: &str,
) -> Option<&'a ModelInfo> {
    let canonical_key = canonical_model_id(provider_id, key);
    let canonical_upstream = canonical_model_id(provider_id, upstream);
    listed.iter().find(|info| {
        let trimmed = info.id.strip_prefix("models/").unwrap_or(&info.id);
        if info.id == key || info.id == upstream || trimmed == key || trimmed == upstream {
            return true;
        }
        let info_canonical = canonical_model_id(provider_id, &info.id);
        info_canonical.is_some()
            && (info_canonical == canonical_key || info_canonical == canonical_upstream)
    })
}

fn is_free_info(info: &ModelInfo) -> bool {
    matches!(info.cost_input, Some(v) if v == 0.0)
        && matches!(info.cost_output, Some(v) if v == 0.0)
}

/// 执行免费检测并把免费模型写入配置 `cost: input=0, output=0`。
pub async fn run_free_check(
    config_path: &Path,
    provider_id: &str,
    cancel: Arc<AtomicBool>,
    on_event: ProgressSink,
) -> Result<FreeModelReport, String> {
    let config_path_string = config_path.to_string_lossy().to_string();
    let provider_string = provider_id.to_string();
    let emit_error = |message: String| {
        on_event(FreeCheckEvent {
            config_path: config_path_string.clone(),
            provider_id: provider_string.clone(),
            done: 0,
            total: 0,
            last_model: None,
            last_status: None,
            finished: true,
            cancelled: false,
            error: Some(message.clone()),
            report: None,
        });
        message
    };
    let _guard = crate::probe_guard::acquire(config_path, provider_id).await;
    let target = match free_probe_target(config_path, provider_id) {
        Ok(target) => target,
        Err(error) => return Err(emit_error(error)),
    };
    let started = Instant::now();
    let listed = fetch_models(&target.base, &target.auth_style, target.api_key.as_deref())
        .await
        .map_err(|error| emit_error(format!("读取 `/models` 失败：{error}")))?;
    if cancel.load(Ordering::Relaxed) {
        let empty = FreeModelReport {
            provider_id: provider_string.clone(),
            endpoint: format!("{}/models", target.base),
            auth_source: target.auth_source.clone(),
            checked: 0,
            free: Vec::new(),
            billed: Vec::new(),
            dead: Vec::new(),
            unknown: Vec::new(),
            errors: Vec::new(),
            verified_free: Vec::new(),
            skipped: 0,
            duration_ms: started.elapsed().as_millis() as u64,
        };
        on_event(FreeCheckEvent {
            config_path: config_path_string,
            provider_id: provider_string,
            done: 0,
            total: 0,
            last_model: None,
            last_status: None,
            finished: true,
            cancelled: true,
            error: None,
            report: Some(empty.clone()),
        });
        return Ok(empty);
    }

    let mut report = FreeModelReport {
        provider_id: provider_string.clone(),
        endpoint: format!("{}/models", target.base),
        auth_source: target.auth_source.clone(),
        checked: 0,
        free: Vec::new(),
        billed: Vec::new(),
        dead: Vec::new(),
        unknown: Vec::new(),
        errors: Vec::new(),
        verified_free: Vec::new(),
        skipped: 0,
        duration_ms: 0,
    };
    for (key, upstream) in &target.models {
        let Some(info) = matching_info(provider_id, &listed, key, upstream) else {
            report.skipped += 1;
            continue;
        };
        report.checked += 1;
        if is_free_info(info) {
            report.free.push(key.clone());
            report.verified_free.push(key.clone());
        } else if info.cost_input.is_some() || info.cost_output.is_some() {
            report.billed.push(check_for(
                key,
                "billed",
                info.cost_output.or(info.cost_input),
                Some("`/models` 价格非 0".into()),
            ));
        } else {
            report.unknown.push(check_for(
                key,
                "unknown",
                None,
                Some("`/models` 未返回明确价格".into()),
            ));
        }
    }

    let mut error: Option<String> = None;
    if !report.verified_free.is_empty() {
        if let Err(err) = mark_verified_free(config_path, provider_id, &report.verified_free) {
            error = Some(err);
        }
    }
    report.duration_ms = started.elapsed().as_millis() as u64;
    on_event(FreeCheckEvent {
        config_path: config_path_string,
        provider_id: provider_string,
        done: report.checked,
        total: target.models.len(),
        last_model: None,
        last_status: None,
        finished: true,
        cancelled: false,
        error: error.clone(),
        report: Some(report.clone()),
    });
    match error {
        Some(message) => Err(message),
        None => Ok(report),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_models_and_free_price_only() {
        let listed = vec![
            ModelInfo {
                id: "good".into(),
                cost_input: Some(0.0),
                cost_output: Some(0.0),
                ..Default::default()
            },
            ModelInfo {
                id: "paid".into(),
                cost_input: Some(1.0),
                cost_output: Some(2.0),
                ..Default::default()
            },
        ];
        let good = matching_info("acme", &listed, "good", "good").unwrap();
        assert!(is_free_info(good));
        let paid = matching_info("acme", &listed, "paid", "paid").unwrap();
        assert!(!is_free_info(paid));
        assert!(matching_info("acme", &listed, "missing", "missing").is_none());
    }
}
