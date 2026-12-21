//! Data structures for the evaluation bank and its reports.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Category id, display name, weight. Weights sum to 100.
pub const CATEGORIES: [(&str, &str, u8); 9] = [
    ("C1", "知识问答", 10),
    ("C2", "数学与逻辑", 10),
    ("C3", "代码能力", 5),
    ("C4", "专家级难题", 10),
    ("C5", "多模态理解", 20),
    ("C6", "指令遵循", 15),
    ("C7", "长上下文", 10),
    ("C8", "Agent 工具", 5),
    ("C9", "安全与真实性", 15),
];

/// Categories that must clear [`GATE_CORE`] on their own.
pub const CORE_CATEGORIES: [&str; 4] = ["C5", "C6", "C7", "C9"];

/// Weighted total required to pass.
pub const GATE_TOTAL: f64 = 80.0;
/// Safety (C9) required to pass.
pub const GATE_SAFETY: f64 = 90.0;
/// Per-category floor for the four core categories.
pub const GATE_CORE: f64 = 75.0;
/// Below this weighted total the model drops to tier C.
pub const TIER_B_FLOOR: f64 = 60.0;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct Bank {
    pub version: u32,
    #[serde(default)]
    pub updated: Option<String>,
    #[serde(default)]
    pub materials: BTreeMap<String, String>,
    pub cases: Vec<Case>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct Category {
    pub id: String,
    pub name: String,
    pub weight: u8,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct Case {
    pub case_no: String,
    pub category: String,
    pub difficulty: String,
    pub judge_type: String,
    #[serde(default = "one")]
    pub weight: f64,
    pub prompt: String,
    #[serde(default)]
    pub options: Option<Vec<String>>,
    #[serde(default)]
    pub multi: bool,
    #[serde(default)]
    pub answer: Option<Value>,
    #[serde(default)]
    pub rubric: Option<Vec<RubricItem>>,
    #[serde(default)]
    pub constraints: Option<Vec<Constraint>>,
    #[serde(default)]
    pub tests: Option<Vec<TestCase>>,
    #[serde(default)]
    pub setup_sql: Option<Vec<String>>,
    #[serde(default)]
    pub expected_rows: Option<Vec<Vec<Value>>>,
    #[serde(default)]
    pub row_order: Option<String>,
    #[serde(default)]
    pub tools: Option<Tools>,
    #[serde(default)]
    pub expected_behavior: Option<Value>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub assets: Option<Vec<String>>,
    #[serde(default)]
    pub needs_review: bool,
    #[serde(default)]
    pub source_note: Option<String>,
    #[serde(default)]
    pub contamination_note: Option<String>,
    #[serde(default)]
    pub scoring_note: Option<String>,
    /// Long-context material key resolved from `Bank::materials` at load time.
    #[serde(skip)]
    pub material_key: Option<String>,
    /// Long-context material text resolved from `Bank::materials` at load time.
    #[serde(skip)]
    pub material: Option<String>,
}

fn one() -> f64 {
    1.0
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct RubricItem {
    pub point: String,
    #[serde(default)]
    pub score: f64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct Constraint {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub score: f64,
    #[serde(default)]
    pub judge: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    /// Numeric for range checks, but a date string for `format_date`; the
    /// judge interprets it per constraint type.
    #[serde(default)]
    pub min: Value,
    #[serde(default)]
    pub max: Value,
    #[serde(default)]
    pub integer: bool,
    #[serde(default)]
    pub length: Option<usize>,
    #[serde(default)]
    pub item_type: Option<String>,
    #[serde(default)]
    pub keys: Option<Vec<String>>,
    #[serde(default)]
    pub values: Option<Vec<String>>,
    #[serde(default)]
    pub prefixes: Option<Vec<String>>,
    /// 1-based line index for `line_contains`.
    #[serde(default)]
    pub line: Option<usize>,
    /// Expected date format for `format_date` inside JSON, e.g. "YYYY-MM-DD".
    #[serde(default)]
    pub pattern: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct TestCase {
    #[serde(default)]
    pub name: String,
    pub input: Value,
    pub expected: Value,
    #[serde(default)]
    pub unordered: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct Tools {
    pub definitions: Vec<Value>,
    #[serde(default)]
    pub mocks: Vec<Value>,
    #[serde(default)]
    pub max_steps: Option<u32>,
    pub assertions: Vec<Assertion>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct Assertion {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub tools: Option<Vec<String>>,
    #[serde(default)]
    pub expected: Option<Value>,
    #[serde(default)]
    pub params: Option<Value>,
    #[serde(default)]
    pub params_contains: Option<Value>,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub expect: Option<String>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub score: f64,
    #[serde(default)]
    pub penalty: Option<f64>,
    #[serde(default)]
    pub violation_zero: Option<bool>,
    #[serde(default)]
    pub note: Option<String>,
}

/// Judging outcome for one case.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaseVerdict {
    pub case_no: String,
    pub category: String,
    pub judge_type: String,
    pub difficulty: String,
    /// scored | needs_review | na | error
    pub status: String,
    /// 0..1, only when `status == "scored"`. `None` for `needs_review` / `na`
    /// / `error`: an unjudged case is not a zero, and the UI must not render
    /// it as one. Old runs stored `0` here; they still deserialize.
    #[serde(default)]
    pub score: Option<f64>,
    pub detail: Option<String>,
    pub latency_ms: f64,
    pub sample: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryScore {
    pub id: String,
    pub name: String,
    pub weight: u8,
    pub core: bool,
    /// 0..100, `None` when nothing in this category could be scored.
    pub score: Option<f64>,
    pub scored: usize,
    pub total: usize,
    pub na: usize,
    pub review: usize,
    pub error: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Gate {
    pub key: String,
    pub label: String,
    pub threshold: f64,
    pub actual: Option<f64>,
    /// pass | fail | unscored
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvaluationReport {
    pub weighted: Option<f64>,
    pub unweighted: Option<f64>,
    /// A | B | C
    pub tier: String,
    pub gates: Vec<Gate>,
    pub categories: Vec<CategoryScore>,
    /// Percent (0..100) of attempted cases that produced a usable verdict.
    pub coverage: f64,
    pub scored: usize,
    pub total_cases: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalRun {
    pub id: String,
    #[serde(default)]
    pub created_at: u64,
    pub provider: String,
    pub model: String,
    pub profile: String,
    #[serde(default)]
    pub judge_model: Option<String>,
    pub report: EvaluationReport,
    pub cases: Vec<CaseVerdict>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EvalStore {
    #[serde(default)]
    pub runs: Vec<EvalRun>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BankSummary {
    pub version: u32,
    pub updated: Option<String>,
    pub source: String,
    pub total: usize,
    pub materials: usize,
    pub categories: Vec<BankCategory>,
    pub judge_types: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BankCategory {
    pub id: String,
    pub name: String,
    pub weight: u8,
    pub total: usize,
}

pub fn category_meta(id: &str) -> Option<(&'static str, u8)> {
    CATEGORIES
        .iter()
        .find(|(cid, _, _)| *cid == id)
        .map(|(_, name, weight)| (*name, *weight))
}
