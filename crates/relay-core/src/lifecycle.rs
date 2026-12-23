//! 模型生命周期：单一状态机、证据判定、事件日志、通知去重与新模型分类。
//!
//! 状态存于 `catalog.json` 的 `CatalogModel` 字段（真源）；本模块只提供
//! 纯状态转移与少量持久化辅助（事件日志、通知冷却）。
//!
//! 判定原则：拉取（endpoint）是权威证据，models.dev 是弱证据，运行时
//! `not_found` 只是线索。任何单次失败都不会直接判 `delisted`。

use crate::catalog::CatalogModel;
#[cfg(not(test))]
use crate::store::data_dir;
use crate::store::{read_json, write_json};
use crate::types::ModelInfo;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const UNKNOWN: &str = "unknown";
pub const CANDIDATE: &str = "candidate";
pub const AVAILABLE: &str = "available";
pub const SUSPECT: &str = "suspect";
pub const DELISTED: &str = "delisted";
pub const ARCHIVED: &str = "archived";

/// 两次 endpoint 确认之间的最小间隔（设计值 6h，留 1h 调度抖动余量）。
pub const CONFIRM_GAP_SECS: u64 = 5 * 60 * 60;

/// 生命周期是否已阻止该模型继续被路由。
pub fn blocks_routing(state: &str) -> bool {
    matches!(state, DELISTED | SUSPECT | ARCHIVED)
}

pub fn state_of(model: &CatalogModel) -> &str {
    if model.lifecycle.is_empty() {
        UNKNOWN
    } else {
        model.lifecycle.as_str()
    }
}

fn set_status(model: &mut CatalogModel, state: &str) {
    model.status = match state {
        AVAILABLE | CANDIDATE => "available".into(),
        _ => "unavailable".into(),
    };
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleEvent {
    pub ts: u64,
    /// `provider/model`
    pub key: String,
    pub from: String,
    pub to: String,
    pub reason: String,
    pub evidence: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct EventLog {
    #[serde(default)]
    events: Vec<LifecycleEvent>,
}

const MAX_EVENTS: usize = 500;

#[cfg(not(test))]
fn events_path() -> PathBuf {
    data_dir().join("lifecycle-events.json")
}

#[cfg(not(test))]
fn notices_path() -> PathBuf {
    data_dir().join("lifecycle-notices.json")
}

#[cfg(test)]
fn scratch_data_dir() -> PathBuf {
    std::env::temp_dir().join(format!("relay-lifecycle-test-{}", std::process::id()))
}

#[cfg(test)]
fn events_path() -> PathBuf {
    scratch_data_dir().join("lifecycle-events.json")
}

#[cfg(test)]
fn notices_path() -> PathBuf {
    scratch_data_dir().join("lifecycle-notices.json")
}

pub fn load_events() -> Vec<LifecycleEvent> {
    read_json::<EventLog>(&events_path())
        .map(|log| log.events)
        .unwrap_or_default()
}

fn push_event(event: LifecycleEvent) {
    let mut log = read_json::<EventLog>(&events_path()).unwrap_or_default();
    log.events.push(event);
    if log.events.len() > MAX_EVENTS {
        let drop = log.events.len() - MAX_EVENTS;
        log.events.drain(0..drop);
    }
    let _ = write_json(&events_path(), &log);
}

/// 若状态发生变化，写一条事件日志并返回 true。
fn transition(
    model: &mut CatalogModel,
    to: &str,
    reason: &str,
    evidence: Option<&str>,
    now: u64,
) -> bool {
    let from = state_of(model).to_string();
    if from == to {
        return false;
    }
    model.lifecycle = to.to_string();
    set_status(model, to);
    push_event(LifecycleEvent {
        ts: now,
        key: model.key.clone(),
        from,
        to: to.to_string(),
        reason: reason.to_string(),
        evidence: evidence.map(str::to_string),
    });
    true
}

/// 上游（或目录）确认该模型存在：清空缺失计数并回到 available。
pub fn mark_available(model: &mut CatalogModel, now: u64, evidence: &str) -> bool {
    let was = state_of(model).to_string();
    model.last_error = None;
    model.last_seen = Some(now);
    model.last_checked = Some(now);
    model.missing_since = None;
    model.confirmations = 0;
    model.replacement = None;
    model.evidence = Some(evidence.into());
    model.auto_imported = false;
    if model.first_seen.is_none() {
        model.first_seen = Some(now);
    }
    if was == ARCHIVED {
        return false;
    }
    transition(model, AVAILABLE, "present", Some(evidence), now)
}

/// 拉取结果里没有该模型。endpoint 需要连续 `confirm_misses` 次（且两次之间
/// 至少间隔 [`CONFIRM_GAP_SECS`]）才升级为 `delisted`；catalog 证据最多到
/// `suspect`，绝不自动禁用。
pub fn mark_missing(
    model: &mut CatalogModel,
    now: u64,
    evidence: &str,
    confirm_misses: u32,
) -> String {
    let prev_checked = model.last_checked;
    model.evidence = Some(evidence.into());
    model.last_checked = Some(now);
    model.auto_imported = false;
    model.missing_since.get_or_insert(now);
    model.last_error = Some(if evidence == "endpoint" {
        "厂商 /models 未返回该模型".into()
    } else {
        "models.dev 目录未收录该模型".into()
    });
    if evidence != "endpoint" {
        if state_of(model) != DELISTED && state_of(model) != ARCHIVED {
            transition(model, SUSPECT, "missing_in_catalog", Some(evidence), now);
        }
        return state_of(model).to_string();
    }
    if state_of(model) == ARCHIVED {
        return ARCHIVED.to_string();
    }
    if model.confirmations == 0 {
        model.confirmations = 1;
    } else {
        let spaced = prev_checked
            .map(|last| now.saturating_sub(last) >= CONFIRM_GAP_SECS)
            .unwrap_or(true);
        if spaced {
            model.confirmations = model.confirmations.saturating_add(1);
        }
    }
    let needed = confirm_misses.max(1);
    if model.confirmations >= needed {
        // 已经是 delisted 时保持（不重复记事件）。
        transition(model, DELISTED, "missing_in_endpoint", Some(evidence), now);
        if state_of(model) != DELISTED {
            model.lifecycle = DELISTED.into();
            set_status(model, DELISTED);
        }
    } else {
        transition(model, SUSPECT, "missing_in_endpoint", Some(evidence), now);
    }
    state_of(model).to_string()
}

/// 用户显式移除：归档保留历史，不参与路由，也不被后续扫描自动恢复。
pub fn archive(model: &mut CatalogModel, now: u64, reason: &str) -> bool {
    transition(model, ARCHIVED, reason, None, now)
}

/// 网关运行时收到 `not_found`：只把模型标为 `suspect`（线索），等待下一次
/// 拉取复核；绝不凭单次运行时错误直接判定下架。返回更新后的状态。
pub fn record_runtime_not_found(provider: &str, model_key: &str) -> Option<String> {
    let _guard = crate::catalog::lock();
    let mut catalog = crate::catalog::load_catalog();
    let now = crate::store::now_secs();
    let position = catalog.models.iter().position(|model| {
        model.key == model_key || (model.provider == provider && model.model_id == model_key)
    });
    let index = match position {
        Some(index) => index,
        None => {
            // catalog 尚未刷新（或该模型是刚写入配置的新条目）时也要留下线索，
            // 否则网关侧的 not_found 会完全丢失。
            let model_id = model_key
                .split_once('/')
                .map(|(_, id)| id)
                .unwrap_or(model_key)
                .to_string();
            let key = if model_key.contains('/') {
                model_key.to_string()
            } else {
                format!("{provider}/{model_key}")
            };
            catalog.models.push(CatalogModel {
                key,
                provider: provider.to_string(),
                model_id,
                lifecycle: UNKNOWN.into(),
                ..Default::default()
            });
            catalog.models.len() - 1
        }
    };
    let model = &mut catalog.models[index];
    let from = state_of(model).to_string();
    if from == DELISTED || from == ARCHIVED {
        return Some(from);
    }
    model.evidence = Some("runtime".into());
    model.missing_since.get_or_insert(now);
    model.last_error = Some("运行时上游返回 not_found".into());
    if from != SUSPECT {
        transition(model, SUSPECT, "runtime_not_found", Some("runtime"), now);
    }
    let state = state_of(model).to_string();
    let _ = crate::catalog::save_catalog(&catalog);
    Some(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(state: &str) -> CatalogModel {
        CatalogModel {
            key: "acme/m1".into(),
            provider: "acme".into(),
            model_id: "m1".into(),
            lifecycle: state.into(),
            status: "unknown".into(),
            ..Default::default()
        }
    }

    #[test]
    fn endpoint_needs_two_spaced_confirmations() {
        let mut m = model(AVAILABLE);
        let t0 = 1_000_000;
        // 第一次缺失 → suspect
        assert_eq!(mark_missing(&mut m, t0, "endpoint", 2), SUSPECT);
        assert_eq!(m.confirmations, 1);
        // 间隔不足（1 分钟）→ 不累计
        assert_eq!(mark_missing(&mut m, t0 + 60, "endpoint", 2), SUSPECT);
        assert_eq!(m.confirmations, 1);
        // 间隔足够 → delisted
        assert_eq!(
            mark_missing(&mut m, t0 + 60 + CONFIRM_GAP_SECS, "endpoint", 2),
            DELISTED
        );
        assert_eq!(m.confirmations, 2);
    }

    #[test]
    fn catalog_missing_is_only_suspect() {
        let mut m = model(AVAILABLE);
        let t0 = 1_000_000;
        assert_eq!(mark_missing(&mut m, t0, "catalog", 2), SUSPECT);
        assert_eq!(mark_missing(&mut m, t0 + 10 * CONFIRM_GAP_SECS, "catalog", 2), SUSPECT);
        assert_eq!(m.lifecycle, SUSPECT);
    }

    #[test]
    fn available_resets_confirmations() {
        let mut m = model(SUSPECT);
        m.confirmations = 1;
        m.missing_since = Some(10);
        assert!(mark_available(&mut m, 20, "endpoint"));
        assert_eq!(m.lifecycle, AVAILABLE);
        assert_eq!(m.confirmations, 0);
        assert!(m.missing_since.is_none());
    }

    #[test]
    fn archived_is_not_revived_by_scan() {
        let mut m = model(ARCHIVED);
        assert!(!mark_available(&mut m, 20, "endpoint"));
        assert_eq!(m.lifecycle, ARCHIVED);
    }
}

// ---------- 通知去重 ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoticeEntry {
    pub state: String,
    pub at: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct NoticeBook {
    #[serde(default)]
    notices: BTreeMap<String, NoticeEntry>,
}

/// 同一模型同一状态在一次“异常事件”里只通知一次；状态升级（如
/// suspect→delisted）立即通知。模型恢复后由 [`forget_notices`] 清除记录，
/// 下次再出问题会重新提醒。返回 true 表示本次应通知。
pub fn claim_notice(key: &str, state: &str, now: u64) -> bool {
    let mut book: NoticeBook = read_json(&notices_path()).unwrap_or_default();
    if let Some(last) = book.notices.get(key) {
        if last.state == state {
            return false;
        }
    }
    book.notices.insert(
        key.to_string(),
        NoticeEntry {
            state: state.to_string(),
            at: now,
        },
    );
    let _ = write_json(&notices_path(), &book);
    true
}

/// 清理已恢复 / 已移除状态的通知记录，让下次再次下架能及时提醒。
pub fn forget_notices(keys: &[String]) {
    if keys.is_empty() {
        return;
    }
    let mut book: NoticeBook = read_json(&notices_path()).unwrap_or_default();
    let mut changed = false;
    for key in keys {
        changed |= book.notices.remove(key).is_some();
    }
    if changed {
        let _ = write_json(&notices_path(), &book);
    }
}

#[cfg(test)]
mod notice_tests {
    use super::*;

    #[test]
    fn notice_is_deduped_but_escalates() {
        let key = format!("test/notice-{}", std::process::id());
        let t = 2_000_000;
        assert!(claim_notice(&key, SUSPECT, t));
        assert!(!claim_notice(&key, SUSPECT, t + 60));
        // 升级为 delisted 立即通知
        assert!(claim_notice(&key, DELISTED, t + 120));
        // 同一状态不重复提醒（哪怕过了很久）
        assert!(!claim_notice(&key, DELISTED, t + 120 + 30 * 3600));
        // 恢复后清除记录，再次异常会重新提醒
        forget_notices(&[key.clone()]);
        assert!(claim_notice(&key, SUSPECT, t + 200_000));
        forget_notices(&[key]);
    }
}

// ---------- 新模型分类 ----------

const NON_CODING: &[&str] = &[
    "embedding",
    "embed-",
    "bge-",
    "rerank",
    "whisper",
    "tts-",
    "dall-e",
    "gpt-image",
    "imagen",
    "sora",
    "moderation",
    "transcribe",
    "realtime",
    "audio-",
    "voice-",
    "aqa",
];

const SMALL_MARKERS: &[&str] = &[
    "mini", "flash", "haiku", "nano", "lite", "small", "tiny", "air", "micro", "instant",
];

/// 旗舰族谱/名称信号（保守列表，只作为弱信号；真正强的依据是能力锚点）。
const FLAGSHIP_MARKERS: &[&str] = &[
    "gpt-5",
    "gpt-6",
    "claude-opus",
    "claude-sonnet",
    "gemini-3",
    "gemini-2.5-pro",
    "deepseek-r",
    "deepseek-v",
    "qwen3-coder",
    "qwen3-max",
    "qwen-max",
    "grok-4",
    "grok-5",
    "kimi-k2",
    "glm-5",
    "minimax-m2",
    "mistral-large",
    "devstral",
    "codex",
];

/// 是否编程相关的新模型候选；返回 `flagship | standard | small`。
///
/// 硬门槛：不是 embedding/语音等非编程模型、`tools != Some(false)`、
/// 已知上下文不小得离谱；旗舰 tier 还要求 `tools == Some(true)`、
/// context ≥ 128k、output 未知或 ≥ 16k，并且有锚点或旗舰族谱信号。
pub fn classify_candidate(
    info: &ModelInfo,
    anchor: Option<&(String, f64, &'static str)>,
) -> Option<&'static str> {
    let id = info.id.to_lowercase();
    let family = info
        .family
        .as_deref()
        .unwrap_or_default()
        .to_lowercase();
    let haystack = format!("{id} {family}");
    if NON_CODING.iter().any(|marker| haystack.contains(marker)) {
        return None;
    }
    if info.tools == Some(false) {
        return None;
    }
    if let Some(context) = info.context {
        if context < 64_000 {
            return None;
        }
    }
    if SMALL_MARKERS.iter().any(|marker| id.contains(marker)) {
        return Some("small");
    }
    let has_strong_name = FLAGSHIP_MARKERS
        .iter()
        .any(|marker| haystack.contains(marker));
    let anchored = anchor
        .map(|(_, factor, _)| *factor >= 0.9)
        .unwrap_or(false);
    let context_ok = info.context.map(|c| c >= 128_000).unwrap_or(false);
    let output_ok = info.output.map(|o| o >= 16_000).unwrap_or(true);
    if info.tools == Some(true) && context_ok && output_ok && (anchored || has_strong_name) {
        Some("flagship")
    } else {
        Some("standard")
    }
}

/// 免费判定只采信明确的 0 价格，缺失不算免费。
pub fn is_known_free(info: &ModelInfo) -> bool {
    matches!(info.cost_input, Some(v) if v == 0.0)
        && matches!(info.cost_output, Some(v) if v == 0.0)
}

#[cfg(test)]
mod classifier_tests {
    use super::*;

    fn info(id: &str, tools: Option<bool>, context: Option<u64>) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            context,
            output: Some(64_000),
            tools,
            ..Default::default()
        }
    }

    #[test]
    fn flagship_needs_tools_and_context() {
        assert_eq!(
            classify_candidate(&info("claude-opus-5", Some(true), Some(200_000)), None),
            Some("flagship")
        );
        // 无 tools 证据不升旗舰
        assert_eq!(
            classify_candidate(&info("claude-opus-5", None, Some(200_000)), None),
            Some("standard")
        );
        // 上下文太小直接排除
        assert_eq!(
            classify_candidate(&info("claude-opus-5", Some(true), Some(32_000)), None),
            None
        );
        // 不支持工具排除
        assert_eq!(
            classify_candidate(&info("gpt-5-chat", Some(false), Some(200_000)), None),
            None
        );
    }

    #[test]
    fn small_and_non_coding() {
        assert_eq!(
            classify_candidate(&info("gpt-5-mini", Some(true), Some(200_000)), None),
            Some("small")
        );
        assert_eq!(
            classify_candidate(&info("text-embedding-3-large", None, Some(8192)), None),
            None
        );
    }

    #[test]
    fn anchor_can_lift_non_familiar_name() {
        let anchor = ("some-anchor".to_string(), 1.0, "exact");
        assert_eq!(
            classify_candidate(&info("acme-coder-1", Some(true), Some(200_000)), Some(&anchor)),
            Some("flagship")
        );
    }
}
