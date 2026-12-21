use crate::catalog::{Catalog, CatalogModel};
use crate::store::{now_secs, read_json, write_json};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Weights {
    pub aa: f64,
    pub swe: f64,
    pub tb: f64,
    pub lcb: f64,
    pub eci: f64,
    /// capability share of the total (0.6 by default)
    pub capability: f64,
    pub quota: f64,
    pub context: f64,
    pub speed: f64,
    pub stability: f64,
}

impl Default for Weights {
    fn default() -> Self {
        Self {
            aa: 0.35,
            swe: 0.25,
            tb: 0.20,
            lcb: 0.10,
            eci: 0.10,
            capability: 0.60,
            quota: 0.45,
            context: 0.25,
            speed: 0.20,
            stability: 0.10,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct CapabilityAnchor {
    pub aa: Option<f64>,
    pub swe: Option<f64>,
    pub tb: Option<f64>,
    pub lcb: Option<f64>,
    pub eci: Option<f64>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ProxyRule {
    pub pattern: String,
    pub anchor: String,
    pub factor: f64,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct VendorQuota {
    pub kind: Option<String>,
    pub rpd: Option<f64>,
    pub rpm: Option<f64>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Measured {
    pub ttft: Option<f64>,
    pub cps: Option<f64>,
    pub ok: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ScoreOverride {
    pub stability: Option<f64>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Ability {
    pub dims: BTreeMap<String, u8>,
    pub strengths: Vec<String>,
    pub confidence: Option<String>,
    pub basis: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Throughput {
    pub ok: Option<bool>,
    pub cps: Option<f64>,
    pub ttft: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct StatusEntry {
    pub status: String,
    pub note: Option<String>,
}

/// One question in the user's custom scoring bank (题库). Running it against a
/// model measures speed/quality and feeds the operational score.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Question {
    /// 编程 | 设计 | 推理 | 长文 | 文档 | 分析 | 综合
    pub dimension: String,
    pub prompt: String,
    /// Expected keyword in the answer; empty = accept any non-empty reply.
    pub check: Option<String>,
    pub enabled: bool,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Scorebook {
    pub updated: Option<String>,
    pub source: Option<String>,
    pub weights: Weights,
    pub capability: BTreeMap<String, CapabilityAnchor>,
    pub proxies: Vec<ProxyRule>,
    pub vendors: BTreeMap<String, VendorQuota>,
    pub measured: BTreeMap<String, Measured>,
    pub overrides: BTreeMap<String, ScoreOverride>,
    pub ability: BTreeMap<String, Ability>,
    pub throughput: BTreeMap<String, Throughput>,
    pub provider_status: BTreeMap<String, StatusEntry>,
    pub model_status: BTreeMap<String, StatusEntry>,
    #[serde(default)]
    pub questions: BTreeMap<String, Question>,
    /// Set once the starter question bank has been seeded, so deleting all
    /// questions does not silently re-add them.
    #[serde(default)]
    pub questions_seeded: bool,
    /// Version of the built-in question presets that has been merged in.
    #[serde(default)]
    pub preset_version: u32,
}

/// Insert or replace one calibration anchor.
pub fn upsert_anchor(id: &str, anchor: CapabilityAnchor) -> Result<(), String> {
    let mut book = load_scorebook();
    book.capability.insert(id.trim().to_lowercase(), anchor);
    book.updated = Some(now_stamp());
    save_scorebook(&book)
}

/// Remove one calibration anchor.
pub fn delete_anchor(id: &str) -> Result<(), String> {
    let mut book = load_scorebook();
    book.capability.remove(&id.trim().to_lowercase());
    book.updated = Some(now_stamp());
    save_scorebook(&book)
}

/// Replace the scoring weights (used by the scenario presets and sliders).
pub fn update_weights(weights: Weights) -> Result<(), String> {
    let mut book = load_scorebook();
    book.weights = weights;
    book.updated = Some(now_stamp());
    save_scorebook(&book)
}

/// Insert or replace one bank question.
pub fn upsert_question(id: &str, question: Question) -> Result<(), String> {
    let mut book = load_scorebook();
    book.questions.insert(id.trim().to_string(), question);
    book.updated = Some(now_stamp());
    save_scorebook(&book)
}

/// Remove one bank question.
pub fn delete_question(id: &str) -> Result<(), String> {
    let mut book = load_scorebook();
    book.questions.remove(id.trim());
    book.updated = Some(now_stamp());
    save_scorebook(&book)
}

/// Persist a per-model measured throughput sample
/// (key is `provider/modelKey`); feeds the speed score.
pub fn save_measured_throughput(
    key: &str,
    ttft: Option<f64>,
    cps: Option<f64>,
    ok: bool,
) -> Result<(), String> {
    let mut book = load_scorebook();
    book.throughput.insert(
        key.trim().to_string(),
        Throughput {
            ok: Some(ok),
            cps,
            ttft,
        },
    );
    book.updated = Some(now_stamp());
    save_scorebook(&book)
}

/// Long-context haystack used by the real evaluation suite: 120 filler lines
/// with three check codes planted on lines 31 / 67 / 103.
fn eval_haystack() -> String {
    const FILLER: [&str; 4] = [
        "这是一段用于长上下文检索测试的填充文本，内容本身没有特别含义。",
        "评测会检查模型能否在大量无关信息中定位到指定行。",
        "请保持注意力，不要被重复的句式干扰。",
        "系统工程中，长上下文能力通常与检索精度和位置鲁棒性有关。",
    ];
    let mut lines = Vec::with_capacity(120);
    for index in 1..=120usize {
        let marker = match index {
            31 => Some("BLUE-FALCON-7319"),
            67 => Some("RED-OTTER-4826"),
            103 => Some("GREEN-HERON-9051"),
            _ => None,
        };
        match marker {
            Some(code) => lines.push(format!(
                "第 {index} 行：本次校验暗号是 {code}，只用于本题。"
            )),
            None => lines.push(format!("第 {index} 行：{}", FILLER[index % FILLER.len()])),
        }
    }
    lines.join("\n")
}

const TOKEN_HINT: &str = "请直接输出最终结果，不要输出思考过程。\n\n";

/// The real six-dimension evaluation suite (mirrors `evaluate_models.py`),
/// plus one overall trade-off question.
pub fn default_questions() -> Vec<(String, Question)> {
    let make = |dimension: &str, prompt: String, check: &str| Question {
        dimension: dimension.to_string(),
        prompt,
        check: Some(check.to_string()),
        enabled: true,
        note: Some("真实评测题".into()),
    };
    vec![
        (
            "preset-real-coding".to_string(),
            make(
                "编程",
                format!(
                    "{TOKEN_HINT}写两个 Python 函数：\n1) merge_intervals(intervals)：合并所有重叠或相邻的闭区间，返回按起点升序排列的列表。\n   示例：[[1,3],[2,6],[8,10],[15,18]] -> [[1,6],[8,10],[15,18]]\n2) word_break(s, words)：判断字符串 s 能否由字典 words 中的词拼接而成（词可重复使用）。\n   示例：word_break(\"leetcode\", [\"leet\",\"code\"]) -> True\n要求：只输出一个 ```python 代码块，不要包含测试代码。"
                ),
                "merge_intervals",
            ),
        ),
        (
            "preset-real-design".to_string(),
            make(
                "设计",
                format!(
                    "{TOKEN_HINT}用单个 HTML 文件实现三档 pricing 卡片。要求：\n- 包含 <!doctype html>、viewport meta、<header>、<main>、<section>\n- 三张卡片，每张有 aria-label\n- 移动端 1 列，宽度 >=768px 时 3 列\n- 主按钮背景色 #2563eb\n只输出一个 ```html 代码块。"
                ),
                "aria-label",
            ),
        ),
        (
            "preset-real-reasoning".to_string(),
            make(
                "推理",
                format!(
                    "{TOKEN_HINT}甲说：不是我。乙说：是丙。丙说：是丁。丁说：丙在说谎。四人中只有一人说真话（只有一人打碎花瓶）。谁打碎花瓶？只输出人名（甲/乙/丙/丁）。"
                ),
                "甲",
            ),
        ),
        (
            "preset-real-longctx".to_string(),
            make(
                "长文",
                format!(
                    "{TOKEN_HINT}下面是一段长文。读完后按顺序输出第 31、67、103 行的校验暗号，每行一个，不要编号。\n<haystack>\n{}\n</haystack>",
                    eval_haystack()
                ),
                "BLUE-FALCON-7319",
            ),
        ),
        (
            "preset-real-docs".to_string(),
            make(
                "文档",
                format!(
                    "{TOKEN_HINT}把以下信息整理成 JSON，只输出 JSON：\n项目名：星河；里程碑 3 个（需求评审 2026-12-01 张三；开发完成 2026-12-15 李四；上线 2026-12-30 王五）；风险 2 条（排期紧、依赖第三方）。\n字段：{{\"project\":\"\",\"milestones\":[{{\"name\":\"\",\"date\":\"YYYY-MM-DD\",\"owner\":\"\"}}],\"risks\":[\"\",\"\"]}}"
                ),
                "星河",
            ),
        ),
        (
            "preset-real-analysis".to_string(),
            make(
                "分析",
                format!(
                    "{TOKEN_HINT}给定 CSV：\n月份,收入,成本\n1,120,80\n2,150,90\n3,90,70\n4,200,110\n计算并只输出 JSON：{{\"total_revenue\":0,\"total_profit\":0,\"best_margin_month\":0,\"max_growth_month\":0}}"
                ),
                "560",
            ),
        ),
        (
            "preset-overall-tradeoff".to_string(),
            make(
                "综合",
                "在「速度更快但价格更高」和「便宜但延迟高」的两个模型之间做选择，给出一套可复用的决策框架。".to_string(),
                "权衡",
            ),
        ),
    ]
}

/// Current built-in preset version. Bump when adding presets so existing banks
/// get the new entries merged (without overwriting user edits).
const PRESET_VERSION: u32 = 2;

/// Seed / migrate the built-in question bank:
/// - first run: insert every preset once;
/// - upgrade: merge newly added presets into an existing bank, never
///   overwriting questions the user may have edited.
pub fn ensure_default_questions(book: &mut Scorebook) -> bool {
    let mut changed = false;
    if !book.questions_seeded {
        for (id, question) in default_questions() {
            book.questions.insert(id, question);
        }
        book.questions_seeded = true;
        book.preset_version = PRESET_VERSION;
        changed = true;
    } else if book.preset_version < PRESET_VERSION {
        for (id, question) in default_questions() {
            book.questions.entry(id).or_insert(question);
        }
        book.preset_version = PRESET_VERSION;
        // Migration itself is a change (version bump), regardless of how many
        // presets were missing.
        changed = true;
    }
    if changed {
        book.updated = Some(now_stamp());
    }
    changed
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnchorSyncReport {
    pub source: String,
    pub total: usize,
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub updated_at: Option<String>,
}

fn same_anchor(a: &CapabilityAnchor, b: &CapabilityAnchor) -> bool {
    a.aa == b.aa && a.swe == b.swe && a.tb == b.tb && a.lcb == b.lcb && a.eci == b.eci
}

/// Re-harvest calibration anchors from the local scoring source
/// (`<source>/model_scores.json`). Existing anchors keep their ids; only the
/// five benchmark values are refreshed, new anchors are added, and anchors
/// missing from the source are left untouched.
pub fn sync_anchors(dir: Option<&Path>) -> Result<AnchorSyncReport, String> {
    let mut book = load_scorebook();
    let dir = match dir {
        Some(dir) => dir.to_path_buf(),
        None => book
            .source
            .as_ref()
            .map(PathBuf::from)
            .ok_or("还没有数据源，请选择导入时的目录（包含 model_scores.json）")?,
    };
    let scores_path = dir.join("model_scores.json");
    let raw = std::fs::read_to_string(&scores_path)
        .map_err(|err| format!("读取 {} 失败：{err}", scores_path.display()))?;
    let legacy: Value =
        serde_json::from_str(&raw).map_err(|err| format!("解析 model_scores.json 失败：{err}"))?;
    let map = legacy
        .get("capability")
        .and_then(Value::as_object)
        .ok_or("数据源中没有 capability 锚点")?;

    let mut added = 0usize;
    let mut updated = 0usize;
    let mut unchanged = 0usize;
    let mut total = 0usize;
    for (key, value) in map {
        total += 1;
        let id = key.to_lowercase();
        let next = CapabilityAnchor {
            aa: value.get("aa").and_then(Value::as_f64),
            swe: value.get("swe").and_then(Value::as_f64),
            tb: value.get("tb").and_then(Value::as_f64),
            lcb: value.get("lcb").and_then(Value::as_f64),
            eci: value.get("eci").and_then(Value::as_f64),
            note: value
                .get("note")
                .and_then(Value::as_str)
                .map(str::to_string),
        };
        match book.capability.get(&id) {
            None => {
                book.capability.insert(id, next);
                added += 1;
            }
            Some(existing) if !same_anchor(existing, &next) => {
                // Preserve an existing note when the source has none.
                let mut merged = next;
                if merged.note.is_none() {
                    merged.note = existing.note.clone();
                }
                book.capability.insert(id, merged);
                updated += 1;
            }
            Some(_) => unchanged += 1,
        }
    }

    book.source = Some(dir.to_string_lossy().to_string());
    let updated_at = legacy
        .pointer("/meta/updated")
        .and_then(Value::as_str)
        .map(str::to_string);
    book.updated = updated_at.clone().or_else(|| Some(now_stamp()));
    save_scorebook(&book)?;

    Ok(AnchorSyncReport {
        source: dir.to_string_lossy().to_string(),
        total,
        added,
        updated,
        unchanged,
        updated_at,
    })
}

/// Record a per-model availability status (from audits / probes) so the
/// ranking's status column reflects reality.
pub fn record_model_status(
    provider_id: &str,
    model_id: &str,
    status: &str,
    note: Option<&str>,
) -> Result<(), String> {
    let mut book = load_scorebook();
    let key = format!("{provider_id}/{model_id}");
    book.model_status.insert(
        key,
        StatusEntry {
            status: status.to_string(),
            note: note.map(str::to_string),
        },
    );
    book.updated = Some(now_stamp());
    save_scorebook(&book)
}

fn now_stamp() -> String {
    // Local time is not trivially available without chrono; reuse epoch secs
    // formatted compactly.
    let secs = crate::store::now_secs();
    format!("epoch:{secs}")
}

pub fn scores_path() -> PathBuf {
    crate::store::data_dir().join("scores.json")
}

pub fn load_scorebook() -> Scorebook {
    read_json(&scores_path()).unwrap_or_default()
}

pub fn save_scorebook(book: &Scorebook) -> Result<(), String> {
    write_json(&scores_path(), book)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReport {
    pub dir: String,
    pub anchors: usize,
    pub proxies: usize,
    pub vendors: usize,
    pub measured: usize,
    pub overrides: usize,
    pub ability: usize,
    pub throughput: usize,
    pub provider_status: usize,
    pub model_status: usize,
    pub updated: Option<String>,
}

/// Import the legacy `~/.config/ai` scoring files.
pub fn import_legacy(dir: &Path) -> Result<ImportReport, String> {
    let scores_path = dir.join("model_scores.json");
    let raw = std::fs::read_to_string(&scores_path)
        .map_err(|err| format!("读取 {} 失败：{err}", scores_path.display()))?;
    let legacy: Value =
        serde_json::from_str(&raw).map_err(|err| format!("解析 model_scores.json 失败：{err}"))?;

    let mut book = Scorebook {
        source: Some(dir.to_string_lossy().to_string()),
        ..Default::default()
    };
    book.updated = legacy
        .pointer("/meta/updated")
        .and_then(Value::as_str)
        .map(str::to_string);

    if let Some(metrics) = legacy.pointer("/meta/weights/capability_metrics") {
        book.weights.aa = metric(metrics, "aa").unwrap_or(book.weights.aa);
        book.weights.swe = metric(metrics, "swe").unwrap_or(book.weights.swe);
        book.weights.tb = metric(metrics, "tb").unwrap_or(book.weights.tb);
        book.weights.lcb = metric(metrics, "lcb").unwrap_or(book.weights.lcb);
        book.weights.eci = metric(metrics, "eci").unwrap_or(book.weights.eci);
    }
    if let Some(cap) = legacy
        .pointer("/meta/weights/capability")
        .and_then(Value::as_f64)
    {
        book.weights.capability = cap;
    }
    for key in ["quota", "context", "speed", "stability"] {
        if let Some(value) = metric(
            legacy
                .pointer("/meta/weights/operational")
                .unwrap_or(&Value::Null),
            key,
        ) {
            match key {
                "quota" => book.weights.quota = value,
                "context" => book.weights.context = value,
                "speed" => book.weights.speed = value,
                "stability" => book.weights.stability = value,
                _ => {}
            }
        }
    }

    if let Some(map) = legacy.get("capability").and_then(Value::as_object) {
        for (key, value) in map {
            book.capability.insert(
                key.to_lowercase(),
                CapabilityAnchor {
                    aa: value.get("aa").and_then(Value::as_f64),
                    swe: value.get("swe").and_then(Value::as_f64),
                    tb: value.get("tb").and_then(Value::as_f64),
                    lcb: value.get("lcb").and_then(Value::as_f64),
                    eci: value.get("eci").and_then(Value::as_f64),
                    note: value
                        .get("note")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                },
            );
        }
    }

    if let Some(items) = legacy.get("proxies").and_then(Value::as_array) {
        for item in items {
            let Some(pattern) = item.get("match").and_then(Value::as_str) else {
                continue;
            };
            let Some(anchor) = item.get("anchor").and_then(Value::as_str) else {
                continue;
            };
            book.proxies.push(ProxyRule {
                pattern: pattern.to_string(),
                anchor: anchor.to_string(),
                factor: item.get("factor").and_then(Value::as_f64).unwrap_or(1.0),
                reason: item
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            });
        }
    }

    if let Some(map) = legacy.get("vendors").and_then(Value::as_object) {
        for (key, value) in map {
            book.vendors.insert(
                key.to_string(),
                VendorQuota {
                    kind: value
                        .get("kind")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    rpd: value.get("rpd").and_then(Value::as_f64),
                    rpm: value.get("rpm").and_then(Value::as_f64),
                    note: value
                        .get("note")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                },
            );
        }
    }

    if let Some(map) = legacy.get("measured").and_then(Value::as_object) {
        for (key, value) in map {
            book.measured.insert(
                key.to_string(),
                Measured {
                    ttft: value.get("ttft").and_then(Value::as_f64),
                    cps: value.get("cps").and_then(Value::as_f64),
                    ok: value.get("ok").and_then(Value::as_bool),
                },
            );
        }
    }

    if let Some(map) = legacy.get("overrides").and_then(Value::as_object) {
        for (key, value) in map {
            book.overrides.insert(
                key.to_string(),
                ScoreOverride {
                    stability: value.get("stability").and_then(Value::as_f64),
                    note: value
                        .get("note")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                },
            );
        }
    }

    if let Some(raw) = read_optional(&dir.join("ability6.json")) {
        if let Some(models) = raw.get("models").and_then(Value::as_object) {
            for (key, value) in models {
                let dims = value
                    .get("六维")
                    .and_then(Value::as_object)
                    .map(|map| {
                        map.iter()
                            .filter_map(|(name, score)| {
                                score.as_u64().map(|score| (name.clone(), score as u8))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                book.ability.insert(
                    key.to_string(),
                    Ability {
                        dims,
                        strengths: string_list(value.get("强项")),
                        confidence: value
                            .get("置信度")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        basis: value
                            .get("依据")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    },
                );
            }
        }
    }

    if let Some(raw) = read_optional(&dir.join("throughput.json")) {
        if let Some(models) = raw.get("models").and_then(Value::as_object) {
            for (key, value) in models {
                book.throughput.insert(
                    key.to_string(),
                    Throughput {
                        ok: value.get("ok").and_then(Value::as_bool),
                        cps: value.get("cps").and_then(Value::as_f64),
                        ttft: value.get("ttft").and_then(Value::as_f64),
                    },
                );
            }
        }
    }

    if let Some(raw) = read_optional(&dir.join("model_status.json")) {
        for section in ["providers", "models"] {
            if let Some(map) = raw.get(section).and_then(Value::as_object) {
                let target = if section == "providers" {
                    &mut book.provider_status
                } else {
                    &mut book.model_status
                };
                for (key, value) in map {
                    target.insert(
                        key.to_string(),
                        StatusEntry {
                            status: value
                                .get("status")
                                .and_then(Value::as_str)
                                .unwrap_or("unknown")
                                .to_string(),
                            note: value
                                .get("note")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                        },
                    );
                }
            }
        }
    }

    save_scorebook(&book)?;

    Ok(ImportReport {
        dir: dir.to_string_lossy().to_string(),
        anchors: book.capability.len(),
        proxies: book.proxies.len(),
        vendors: book.vendors.len(),
        measured: book.measured.len(),
        overrides: book.overrides.len(),
        ability: book.ability.len(),
        throughput: book.throughput.len(),
        provider_status: book.provider_status.len(),
        model_status: book.model_status.len(),
        updated: book.updated.clone(),
    })
}

fn read_optional(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn metric(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

// ---------- computation ----------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Contribution {
    pub name: String,
    pub raw: Option<f64>,
    pub normalized: Option<f64>,
    pub weight: f64,
    pub contribution: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScoreDetail {
    pub capability: Option<f64>,
    pub operational: f64,
    pub total: Option<f64>,
    pub quota: f64,
    pub context: f64,
    pub speed: f64,
    pub stability: f64,
    /// A | B | C
    pub tier: String,
    /// high | low | none
    pub confidence: String,
    /// exact | proxy | none
    pub how: String,
    pub anchor: Option<String>,
    pub factor: Option<f64>,
    pub note: Option<String>,
    pub ability: Option<Ability>,
    pub status: String,
    pub status_note: Option<String>,
    pub selectable: bool,
    pub contributions: Vec<Contribution>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScoredModel {
    pub key: String,
    pub provider: String,
    pub model_id: String,
    pub name: Option<String>,
    pub context: Option<u64>,
    pub output: Option<u64>,
    pub cost_input: Option<f64>,
    pub cost_output: Option<f64>,
    pub disabled: bool,
    pub score: ScoreDetail,
}

pub fn score_catalog(catalog: &Catalog, book: &Scorebook) -> Vec<ScoredModel> {
    let proxies: Vec<(Regex, &ProxyRule)> = book
        .proxies
        .iter()
        .filter_map(|rule| Regex::new(&rule.pattern).ok().map(|regex| (regex, rule)))
        .collect();

    catalog
        .models
        .iter()
        .map(|model| score_model(model, book, &proxies))
        .collect()
}

/// 模型是否命中能力锚点（精确或代理规则）。返回 `(锚点名, factor, 命中方式)`。
/// 新模型分类只用它判断“有没有可依据的能力分数”，不臆造分数。
pub fn capability_anchor(
    book: &Scorebook,
    model_id: &str,
) -> Option<(String, f64, &'static str)> {
    let bare = bare_model_id(model_id);
    if book.capability.contains_key(&bare.to_lowercase()) {
        return Some((bare, 1.0, "exact"));
    }
    for rule in &book.proxies {
        let Ok(regex) = Regex::new(&rule.pattern) else {
            continue;
        };
        if regex.is_match(&bare) && book.capability.contains_key(&rule.anchor.to_lowercase()) {
            return Some((rule.anchor.clone(), rule.factor, "proxy"));
        }
    }
    None
}

fn score_model(
    model: &CatalogModel,
    book: &Scorebook,
    proxies: &[(Regex, &ProxyRule)],
) -> ScoredModel {
    let bare = bare_model_id(&model.model_id);
    let exact = book.capability.get(&bare.to_lowercase());

    let (anchor_key, anchor, factor, how, confidence, note) = if let Some(anchor) = exact {
        (
            Some(bare.clone()),
            Some(anchor.clone()),
            1.0,
            "exact",
            "high",
            anchor.note.clone(),
        )
    } else if let Some((_, rule)) = proxies
        .iter()
        .find(|(regex, _)| regex.is_match(&bare))
        .map(|(regex, rule)| (regex, rule))
    {
        match book.capability.get(&rule.anchor.to_lowercase()).cloned() {
            Some(anchor) => (
                Some(rule.anchor.clone()),
                Some(anchor),
                rule.factor,
                "proxy",
                "low",
                rule.reason.clone(),
            ),
            None => (None, None, 1.0, "none", "none", None),
        }
    } else {
        (None, None, 1.0, "none", "none", None)
    };

    let mut contributions = Vec::new();
    let capability = anchor.as_ref().and_then(|anchor| {
        let metrics = [
            ("aa", anchor.aa, book.weights.aa),
            ("swe", anchor.swe, book.weights.swe),
            ("tb", anchor.tb, book.weights.tb),
            ("lcb", anchor.lcb, book.weights.lcb),
            ("eci", anchor.eci, book.weights.eci),
        ];
        let mut total_w = 0.0;
        let mut acc = 0.0;
        for (name, raw, weight) in metrics {
            let normalized = raw.map(|value| {
                if name == "eci" {
                    clamp((value - 130.0) / 25.0 * 100.0)
                } else {
                    clamp(value)
                }
            });
            if let Some(normalized) = normalized {
                acc += normalized * weight;
                total_w += weight;
                contributions.push(Contribution {
                    name: name.into(),
                    raw,
                    normalized: Some(round(normalized)),
                    weight,
                    contribution: round(normalized * weight),
                });
            }
        }
        if total_w == 0.0 {
            None
        } else {
            let score = acc / total_w * factor;
            Some(clamp(score))
        }
    });

    let quota = quota_score(book.vendors.get(&model.provider));
    let context = context_score(model.context);
    let measured = book.measured.get(&model.provider);
    let throughput = lookup_throughput(book, model);
    let speed = speed_score(
        measured.and_then(|m| m.ttft),
        measured.and_then(|m| m.cps),
        throughput.and_then(|t| t.ttft),
        throughput.and_then(|t| t.cps),
    );

    let status_entry = lookup_status(book, model);
    // Status resolution: explicit imported/probed status first, then the last
    // measured throughput of this provider/model ("ok" = 实测通过), otherwise
    // unknown (nothing has ever tested this model).
    let (status, status_note) = match status_entry {
        Some(entry) => (entry.status.clone(), entry.note.clone()),
        None => match throughput.and_then(|entry| entry.ok) {
            Some(true) => ("ok".into(), Some("实测通过".into())),
            Some(false) => ("error".into(), Some("实测失败".into())),
            None => ("unknown".into(), Some("未探测".into())),
        },
    };
    let provider_kind = book
        .vendors
        .get(&model.provider)
        .and_then(|vendor| vendor.kind.as_deref());
    let mut stability = stability_score(measured.and_then(|m| m.ok), provider_kind);
    if let Some(entry) = lookup_override(book, model) {
        if let Some(value) = entry.stability {
            stability = clamp(value);
        }
    }
    if !matches!(status.as_str(), "unknown" | "ok" | "") {
        stability = stability.min(30.0);
    }

    let operational = clamp(
        quota * book.weights.quota
            + context * book.weights.context
            + speed * book.weights.speed
            + stability * book.weights.stability,
    );

    contributions.extend([
        Contribution {
            name: "quota".into(),
            raw: None,
            normalized: Some(round(quota)),
            weight: book.weights.quota,
            contribution: round(quota * book.weights.quota),
        },
        Contribution {
            name: "context".into(),
            raw: model.context.map(|value| value as f64),
            normalized: Some(round(context)),
            weight: book.weights.context,
            contribution: round(context * book.weights.context),
        },
        Contribution {
            name: "speed".into(),
            raw: None,
            normalized: Some(round(speed)),
            weight: book.weights.speed,
            contribution: round(speed * book.weights.speed),
        },
        Contribution {
            name: "stability".into(),
            raw: None,
            normalized: Some(round(stability)),
            weight: book.weights.stability,
            contribution: round(stability * book.weights.stability),
        },
    ]);

    let tier = match how {
        "exact" => "A",
        "proxy" => "B",
        _ => "C",
    }
    .to_string();
    let total = capability.map(|capability| {
        clamp(book.weights.capability * capability + (1.0 - book.weights.capability) * operational)
    });

    let selectable = !model.disabled && matches!(status.as_str(), "unknown" | "ok" | "");

    ScoredModel {
        key: model.key.clone(),
        provider: model.provider.clone(),
        model_id: model.model_id.clone(),
        name: model.name.clone(),
        context: model.context,
        output: model.output,
        cost_input: model.cost_input,
        cost_output: model.cost_output,
        disabled: model.disabled,
        score: ScoreDetail {
            capability: capability.map(round),
            operational: round(operational),
            total: total.map(round),
            quota: round(quota),
            context: round(context),
            speed: round(speed),
            stability: round(stability),
            tier,
            confidence: confidence.into(),
            how: how.into(),
            anchor: anchor_key,
            factor: if how == "exact" { None } else { Some(factor) },
            note,
            ability: lookup_ability(book, model),
            status,
            status_note,
            selectable,
            contributions,
        },
    }
}

fn bare_model_id(model_id: &str) -> String {
    let last = model_id.rsplit('/').next().unwrap_or(model_id);
    last.trim_end_matches(":free").to_string()
}

fn clamp(value: f64) -> f64 {
    value.clamp(0.0, 100.0)
}

fn round(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn quota_score(vendor: Option<&VendorQuota>) -> f64 {
    let Some(vendor) = vendor else {
        return 50.0;
    };
    match vendor.kind.as_deref() {
        Some("trial") => return 55.0,
        Some("credits") => return 60.0,
        Some("subscription") => return 65.0,
        Some("metered") => return 55.0,
        _ => {}
    }
    if let Some(rpd) = vendor.rpd {
        for (edge, score) in [
            (1000.0, 100.0),
            (500.0, 90.0),
            (200.0, 80.0),
            (100.0, 70.0),
            (50.0, 60.0),
        ] {
            if rpd >= edge {
                return score;
            }
        }
        return 40.0;
    }
    if let Some(rpm) = vendor.rpm {
        return (rpm * 1.2).clamp(10.0, 70.0);
    }
    50.0
}

fn context_score(context: Option<u64>) -> f64 {
    let Some(context) = context else {
        return 40.0;
    };
    for (edge, score) in [
        (1_000_000, 95.0),
        (512_000, 85.0),
        (256_000, 75.0),
        (128_000, 60.0),
        (64_000, 45.0),
        (32_000, 30.0),
    ] {
        if context >= edge {
            return score;
        }
    }
    20.0
}

fn speed_score(
    ttft: Option<f64>,
    cps: Option<f64>,
    fallback_ttft: Option<f64>,
    fallback_cps: Option<f64>,
) -> f64 {
    let ttft = ttft.or(fallback_ttft);
    let cps = cps.or(fallback_cps);
    if ttft.is_none() && cps.is_none() {
        return 50.0;
    }
    let mut score = 50.0;
    if let Some(ttft) = ttft {
        score += if ttft <= 1.0 {
            25.0
        } else if ttft <= 2.5 {
            12.0
        } else if ttft <= 5.0 {
            -10.0
        } else {
            -25.0
        };
    }
    if let Some(cps) = cps {
        score += if cps >= 150.0 {
            25.0
        } else if cps >= 80.0 {
            15.0
        } else if cps >= 30.0 {
            0.0
        } else {
            -10.0
        };
    }
    clamp(score)
}

fn stability_score(ok: Option<bool>, provider_kind: Option<&str>) -> f64 {
    match ok {
        Some(false) => 30.0,
        Some(true) => {
            if provider_kind == Some("quota") {
                70.0
            } else {
                85.0
            }
        }
        None => 60.0,
    }
}

fn lookup_variants<'a, T>(map: &'a BTreeMap<String, T>, model: &CatalogModel) -> Option<&'a T> {
    let full = format!("{}/{}", model.provider, model.model_id);
    let doubled = format!("{}/{}", model.provider, model.key);
    let prefix = format!("{}/", model.provider);
    let bare = model.key.trim_start_matches(&prefix);
    for key in [
        model.key.as_str(),
        full.as_str(),
        doubled.as_str(),
        model.model_id.as_str(),
        bare,
    ] {
        if let Some(value) = map.get(key) {
            return Some(value);
        }
        // Imported legacy scorebooks use lowercase provider/id keys while the
        // catalog preserves the config's casing — match case-insensitively so
        // status/throughput data is not silently lost.
        let lower = key.to_lowercase();
        if lower != key {
            if let Some(value) = map.get(&lower) {
                return Some(value);
            }
        }
    }
    None
}

fn lookup_ability(book: &Scorebook, model: &CatalogModel) -> Option<Ability> {
    lookup_variants(&book.ability, model).cloned()
}

fn lookup_throughput<'a>(book: &'a Scorebook, model: &CatalogModel) -> Option<&'a Throughput> {
    lookup_variants(&book.throughput, model)
}

fn lookup_status<'a>(book: &'a Scorebook, model: &CatalogModel) -> Option<&'a StatusEntry> {
    lookup_variants(&book.model_status, model)
        .or_else(|| book.provider_status.get(&model.provider))
        .or_else(|| book.provider_status.get(&model.provider.to_lowercase()))
}

fn lookup_override<'a>(book: &'a Scorebook, model: &CatalogModel) -> Option<&'a ScoreOverride> {
    lookup_variants(&book.overrides, model)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Recommendation {
    pub key: String,
    pub provider: String,
    pub model_id: String,
    pub total: Option<f64>,
    pub operational: f64,
    pub tier: String,
    pub confidence: String,
    pub reason: String,
}

pub fn recommend(
    models: &[ScoredModel],
    limit: usize,
    include_unscored: bool,
) -> Vec<Recommendation> {
    let mut eligible: Vec<&ScoredModel> = models
        .iter()
        .filter(|model| model.score.selectable)
        .filter(|model| include_unscored || model.score.total.is_some())
        .collect();
    eligible.sort_by(|a, b| {
        let a_total = a.score.total.unwrap_or(-1.0);
        let b_total = b.score.total.unwrap_or(-1.0);
        b_total
            .partial_cmp(&a_total)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.score
                    .operational
                    .partial_cmp(&a.score.operational)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });
    eligible
        .into_iter()
        .take(limit)
        .map(|model| Recommendation {
            key: model.key.clone(),
            provider: model.provider.clone(),
            model_id: model.model_id.clone(),
            total: model.score.total,
            operational: model.score.operational,
            tier: model.score.tier.clone(),
            confidence: model.score.confidence.clone(),
            reason: match model.score.how.as_str() {
                "exact" => format!("{} 层 · 同款锚点", model.score.tier),
                "proxy" => format!(
                    "{} 层 · {} 代理 ×{}",
                    model.score.tier,
                    model.score.anchor.clone().unwrap_or_default(),
                    model.score.factor.unwrap_or(1.0)
                ),
                _ => "C 层 · 仅运营分".to_string(),
            },
        })
        .collect()
}

/// Record the outcome of a provider chat probe so the ranking's status column
/// shows real availability instead of "unknown".
pub fn record_provider_status(
    provider_id: &str,
    ok: bool,
    note: Option<String>,
) -> Result<(), String> {
    let mut book = load_scorebook();
    book.provider_status.insert(
        provider_id.to_string(),
        StatusEntry {
            status: if ok { "ok".into() } else { "error".into() },
            note,
        },
    );
    book.updated = Some(now_stamp());
    save_scorebook(&book)
}

/// Persist the effective weights back into settings (used by the UI).
pub fn scorebook_summary(book: &Scorebook) -> Value {
    serde_json::json!({
        "updated": book.updated,
        "anchors": book.capability.len(),
        "proxies": book.proxies.len(),
        "vendors": book.vendors.len(),
        "measured": book.measured.len(),
        "overrides": book.overrides.len(),
        "ability": book.ability.len(),
        "throughput": book.throughput.len(),
        "source": book.source,
        "questions": book.questions.len(),
        "providerStatus": book.provider_status.len(),
        "modelStatus": book.model_status.len(),
        "importedAt": now_secs(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Catalog, CatalogModel};

    fn model(provider: &str, id: &str) -> CatalogModel {
        CatalogModel {
            key: format!("{provider}/{id}"),
            provider: provider.to_string(),
            model_id: id.to_string(),
            ..Default::default()
        }
    }

    fn catalog(models: Vec<CatalogModel>) -> Catalog {
        Catalog {
            updated_at: None,
            models,
        }
    }

    #[test]
    fn seeds_default_questions_only_once() {
        let mut book = Scorebook::default();
        assert!(ensure_default_questions(&mut book));
        assert_eq!(book.questions.len(), default_questions().len());
        assert!(book.questions_seeded);
        // A second call must not re-seed.
        assert!(!ensure_default_questions(&mut book));
        // Deleting everything afterwards must not bring them back.
        book.questions.clear();
        assert!(!ensure_default_questions(&mut book));
        assert!(book.questions.is_empty());
    }

    #[test]
    fn default_questions_cover_all_dimensions() {
        let dims: std::collections::BTreeSet<String> = default_questions()
            .into_iter()
            .map(|(_, question)| question.dimension)
            .collect();
        for expected in ["编程", "推理", "长文", "文档", "分析", "设计", "综合"] {
            assert!(dims.contains(expected), "missing dimension {expected}");
        }
    }

    #[test]
    fn status_lookup_is_case_insensitive() {
        let mut book = Scorebook::default();
        book.model_status.insert(
            "cline/google/gemma-4-26b-a4b-it:free".into(),
            StatusEntry {
                status: "unavailable".into(),
                note: Some("端点不支持该模型".into()),
            },
        );
        let scored = score_catalog(
            &catalog(vec![model("Cline", "google/gemma-4-26b-a4b-it:free")]),
            &book,
        );
        assert_eq!(scored[0].score.status, "unavailable");
        assert_eq!(
            scored[0].score.status_note.as_deref(),
            Some("端点不支持该模型")
        );
    }

    #[test]
    fn status_falls_back_to_measured_throughput() {
        let mut book = Scorebook::default();
        book.throughput.insert(
            "nous/meituan/longcat-2.5:free".into(),
            Throughput {
                ok: Some(true),
                cps: Some(52.0),
                ttft: Some(180.0),
            },
        );
        let scored = score_catalog(
            &catalog(vec![model("nous", "meituan/longcat-2.5:free")]),
            &book,
        );
        assert_eq!(scored[0].score.status, "ok");
    }

    #[test]
    fn status_unknown_without_data() {
        let scored = score_catalog(
            &catalog(vec![model("openrouter", "qwen/qwen3.8-max-0902")]),
            &Scorebook::default(),
        );
        assert_eq!(scored[0].score.status, "unknown");
        assert_eq!(scored[0].score.status_note.as_deref(), Some("未探测"));
    }
}
