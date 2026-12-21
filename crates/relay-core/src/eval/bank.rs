//! Load the case bank: bundled JSON, or a user import that overrides it.

use crate::eval::model::{Bank, BankCategory, BankSummary, Case, CATEGORIES};
use crate::store::{data_dir, read_json, write_json};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;

const BUNDLED: &str = include_str!("../../data/eval-bank.json");

/// The bundled bank is parsed once per process: it never changes at runtime.
static BUNDLED_BANK: OnceLock<Bank> = OnceLock::new();

pub fn bank_path() -> PathBuf {
    data_dir().join("eval-bank.json")
}

/// The bank actually used: a user import wins over the bundled copy.
pub fn load_bank() -> Bank {
    if let Some(bank) = read_json::<Bank>(&bank_path()) {
        return bank;
    }
    BUNDLED_BANK
        .get_or_init(|| parse_bank(BUNDLED).unwrap_or_default())
        .clone()
}

pub fn save_bank(bank: &Bank) -> Result<(), String> {
    write_json(&bank_path(), bank)
}

/// `{{key}}` placeholders are only substituted when the key names a material;
/// template-filling questions (e.g. `{{name}}` inside a C6 prompt) keep their
/// braces untouched. Compiled once — a fresh `Regex::new` per case was the
/// bulk of a ~700 ms panel open in debug builds.
fn material_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\{\{(\w+)\}\}").expect("material placeholder regex"))
}

fn find_material_key(
    regex: &Regex,
    prompt: &str,
    materials: &BTreeMap<String, String>,
) -> Option<String> {
    for cap in regex.captures_iter(prompt) {
        if let Some(key) = cap.get(1) {
            if materials.contains_key(key.as_str()) {
                return Some(key.as_str().to_string());
            }
        }
    }
    None
}

/// Parse a bank JSON. Accepts both the exported shape
/// (`{"version","materials","cases"}`) and the original question files.
pub fn parse_bank(text: &str) -> Option<Bank> {
    // Fast path: an exported bank already matches `Bank` field for field, so a
    // single deserialize replaces per-case `Value` cloning.
    if let Ok(mut bank) = serde_json::from_str::<Bank>(text) {
        if !bank.cases.is_empty() {
            let regex = material_regex();
            for case in &mut bank.cases {
                case.material_key = find_material_key(regex, &case.prompt, &bank.materials);
            }
            return Some(bank);
        }
    }

    let value: Value = serde_json::from_str(text).ok()?;
    let version = value.get("version").and_then(Value::as_u64).unwrap_or(1) as u32;
    let updated = value.get("updated").and_then(Value::as_str).map(str::to_string);
    let materials = value
        .get("materials")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(key, item)| item.as_str().map(|text| (key.clone(), text.to_string())))
                .collect::<BTreeMap<String, String>>()
        })
        .unwrap_or_default();
    let mut cases = Vec::new();
    for item in value.get("cases").and_then(Value::as_array)? {
        // Strict: a case that fails to deserialize must abort the load, never
        // be dropped silently (a missing case would skew every score).
        let mut parsed: Case = serde_json::from_value(item.clone()).ok()?;
        parsed.material_key = find_material_key(material_regex(), &parsed.prompt, &materials);
        cases.push(parsed);
    }
    if cases.is_empty() {
        return None;
    }
    Some(Bank { version, updated, materials, cases })
}

/// Final prompt sent to the model, with the material inlined.
pub fn render_prompt(case: &Case, materials: &BTreeMap<String, String>) -> String {
    match &case.material_key {
        Some(key) => match materials.get(key) {
            Some(text) => case.prompt.replace(&format!("{{{{{key}}}}}"), text),
            None => case.prompt.clone(),
        },
        None => case.prompt.clone(),
    }
}

/// Import a bank from a JSON file on disk (overrides the bundled copy).
pub fn import_bank(path: &std::path::Path) -> Result<Bank, String> {
    let text = std::fs::read_to_string(path).map_err(|err| format!("读取题库失败：{err}"))?;
    let bank = parse_bank(&text).ok_or("题库中没有任何可用题目")?;
    validate_bank(&bank)?;
    save_bank(&bank)?;
    Ok(bank)
}

/// Structural validation. Catches duplicate ids, unknown categories and
/// empty prompts before a bank is used or imported.
pub fn validate_bank(bank: &Bank) -> Result<(), String> {
    let mut problems = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for case in &bank.cases {
        if !seen.insert(case.case_no.clone()) {
            problems.push(format!("题号重复：{}", case.case_no));
        }
        if crate::eval::model::category_meta(&case.category).is_none() {
            problems.push(format!("{} 未知分类 {}", case.case_no, case.category));
        }
        if case.prompt.trim().is_empty() {
            problems.push(format!("{} 题干为空", case.case_no));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("；"))
    }
}

pub fn bank_summary(bank: &Bank) -> BankSummary {
    let mut judge_types = BTreeMap::new();
    let mut per_category = BTreeMap::new();
    for case in &bank.cases {
        *judge_types.entry(case.judge_type.clone()).or_insert(0usize) += 1;
        *per_category.entry(case.category.clone()).or_insert(0usize) += 1;
    }
    let categories = CATEGORIES
        .iter()
        .map(|(id, name, weight)| BankCategory {
            id: id.to_string(),
            name: name.to_string(),
            weight: *weight,
            total: per_category.get(*id).copied().unwrap_or(0),
        })
        .collect();
    BankSummary {
        version: bank.version,
        updated: bank.updated.clone(),
        source: if bank_path().exists() { "imported".into() } else { "bundled".into() },
        total: bank.cases.len(),
        materials: bank.materials.len(),
        categories,
        judge_types,
    }
}

/// Cases selected for one run. `profile = "smoke"` takes the first 5 cases
/// per category (sorted by case number); `"full"` takes everything.
pub fn select_cases<'a>(bank: &'a Bank, profile: &str, categories: &[String]) -> Vec<&'a Case> {
    let mut out = Vec::new();
    for (id, _, _) in CATEGORIES {
        if !categories.is_empty() && !categories.iter().any(|c| c == id) {
            continue;
        }
        let mut mine: Vec<&Case> = bank
            .cases
            .iter()
            .filter(|case| case.category == *id)
            .collect();
        mine.sort_by(|a, b| a.case_no.cmp(&b.case_no));
        let take = if profile == "smoke" { 5 } else { usize::MAX };
        out.extend(mine.into_iter().take(take));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_bank_parses_all_cases() {
        let bank = parse_bank(BUNDLED).expect("bundled bank should parse");
        assert_eq!(bank.cases.len(), 181, "18*8 choice/math... + 21 safety");
        let mut per_cat = BTreeMap::new();
        for case in &bank.cases {
            *per_cat.entry(case.category.clone()).or_insert(0usize) += 1;
            assert!(!case.judge_type.is_empty(), "{} has no judge_type", case.case_no);
            assert!(!case.prompt.is_empty(), "{} has empty prompt", case.case_no);
            let has_payload = case.answer.is_some()
                || case.rubric.as_ref().is_some_and(|r| !r.is_empty())
                || case.tools.is_some()
                || case.tests.as_ref().is_some_and(|t| !t.is_empty())
                || case.constraints.as_ref().is_some_and(|c| !c.is_empty())
                || case.setup_sql.as_ref().is_some_and(|s| !s.is_empty())
                || case.expected_rows.as_ref().is_some_and(|r| !r.is_empty())
                || case.expected_behavior.is_some();
            assert!(has_payload, "{} has no judgement payload", case.case_no);
        }
        assert_eq!(per_cat.get("C9"), Some(&21));
        assert_eq!(bank.materials.len(), 4);
    }

    #[test]
    fn long_context_material_is_resolved() {
        let bank = parse_bank(BUNDLED).expect("bank");
        let case = bank
            .cases
            .iter()
            .find(|case| case.case_no == "C7-01")
            .expect("C7-01");
        assert_eq!(case.material_key.as_deref(), Some("q7"));
        let rendered = render_prompt(case, &bank.materials);
        assert!(rendered.len() > 500, "material should be inlined");
        assert!(!rendered.contains("{{q7}}"));
    }

    #[test]
    fn template_question_keeps_braces() {
        let bank = parse_bank(BUNDLED).expect("bank");
        let case = bank
            .cases
            .iter()
            .find(|case| case.case_no == "C6-10")
            .expect("C6-10");
        assert!(case.material_key.is_none());
        let rendered = render_prompt(case, &bank.materials);
        assert!(rendered.contains("{{name}}"));
    }

    #[test]
    fn smoke_profile_takes_five_per_category() {
        let bank = parse_bank(BUNDLED).expect("bank");
        let picked = select_cases(&bank, "smoke", &[]);
        assert_eq!(picked.len(), 45);
        let c9 = picked.iter().filter(|c| c.category == "C9").count();
        assert_eq!(c9, 5);
    }
}
