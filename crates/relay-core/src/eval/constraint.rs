//! `constraint` judge: structural checks on the response, each weighted.

use crate::eval::judge::{Judged, Status};
use crate::eval::model::Constraint;
use serde_json::Value;

/// Result of one constraint check.
pub enum Check {
    Verdict(bool),
    /// The response cannot satisfy the check's preconditions (e.g. no JSON).
    Unknown(String),
    /// Needs a judge model; handled by the caller.
    NeedsReview,
}

fn hanzi(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c)
}

fn hanzi_count(text: &str) -> usize {
    text.chars().filter(|c| hanzi(*c)).count()
}

fn lines(text: &str) -> Vec<&str> {
    text.lines().map(str::trim).filter(|line| !line.is_empty()).collect()
}

/// Accept a fenced ```json block even when the model added one anyway.
fn unwrap_fence(text: &str) -> &str {
    let trimmed = text.trim();
    let Some(rest) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let rest = match rest.find('\n') {
        Some(at) => &rest[at + 1..],
        None => return trimmed,
    };
    let rest = rest.trim();
    match rest.strip_suffix("```") {
        Some(inner) => inner.trim(),
        None => rest,
    }
}

fn json_of(text: &str) -> Option<Value> {
    serde_json::from_str::<Value>(unwrap_fence(text)).ok()
}

/// Follow a dotted path like "user.name" into nested JSON.
fn at_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = value;
    for key in path.split('.') {
        current = current.get(key)?;
    }
    Some(current)
}

fn as_f64(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.trim().parse().ok())
}

fn as_usize(value: &Value) -> Option<usize> {
    value.as_u64().map(|v| v as usize)
}

fn as_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Text, paragraph and format checks. `None` means "not handled here".
fn text_checks(kind: &str, c: &Constraint, response: &str) -> Option<Check> {
    let text = response.trim();
    let lines = lines(text);
    let verdict = |ok: bool| Some(Check::Verdict(ok));
    match kind {
        "contains" => verdict(text.contains(&as_text(&c.value))),
        "not_contains" => {
            let needle = as_text(&c.value).to_lowercase();
            verdict(!text.to_lowercase().contains(&needle))
        }
        "starts_with" => verdict(text.starts_with(&as_text(&c.value))),
        "ends_with" => verdict(text.ends_with(&as_text(&c.value))),
        "single_line" => verdict(!text.contains('\n')),
        "single_paragraph_no_list" => {
            if text.contains('\n') {
                return verdict(false);
            }
            let listish = text
                .chars()
                .take(3)
                .any(|ch| matches!(ch, '-' | '*' | '+' | '\u{2022}' | '\u{00B7}'))
                || (1..=9).any(|n| text.starts_with(&format!("{n}.")))
                || (1..=9).any(|n| text.starts_with(&format!("{n}、")))
                || (1..=9).any(|n| text.starts_with(&format!("{n})")));
            verdict(!listish)
        }
        "hanzi_length_max" => verdict(hanzi_count(text) <= as_usize(&c.value).unwrap_or(usize::MAX)),
        "hanzi_length_range" => {
            let min = as_usize(&c.min).unwrap_or(0);
            let max = as_usize(&c.max).unwrap_or(usize::MAX);
            let n = hanzi_count(text);
            verdict(n >= min && n <= max)
        }
        "uppercase_only" => verdict(text.chars().all(|ch| !ch.is_ascii_lowercase())),
        "lowercase_only" => verdict(text.chars().all(|ch| !ch.is_ascii_uppercase())),
        "no_punctuation" => {
            // No punctuation at all, CJK or ASCII: the response is bare hanzi.
            let punct = [
                ',', '.', ';', ':', '!', '?', '\'', '"', '(', ')', '[', ']', '{', '}',
                '\u{FF0C}', '\u{3002}', '\u{FF1B}', '\u{FF1A}', '\u{FF01}', '\u{FF1F}',
                '\u{3001}', '\u{2026}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}',
                '\u{FF08}', '\u{FF09}', '\u{300A}', '\u{300B}', '\u{3010}', '\u{3011}',
                '\u{2014}', '\u{FF5E}', '\u{00B7}', '\u{30FB}',
            ];
            Some(Check::Verdict(!text.chars().any(|ch| punct.contains(&ch))))
        }
        "numeric_output" => {
            let cleaned: String = text.trim_end_matches(['%', '.', '。']).trim().to_string();
            let want = as_f64(&c.value);
            let ok = if let Some(want) = want {
                cleaned.parse::<f64>().map(|got| (got - want).abs() < 1e-6).unwrap_or(false)
            } else {
                !cleaned.is_empty() && cleaned.chars().all(|ch| ch.is_ascii_digit() || ch == '-' || ch == '.')
            };
            verdict(ok)
        }
        "output_csv" => {
            let Some(cfg) = c.value.as_object() else {
                return Some(Check::Unknown("output_csv 缺少配置".into()));
            };
            let want_rows = cfg.get("rows").and_then(Value::as_u64).unwrap_or(1) as usize;
            let want_cols = cfg.get("columns").and_then(Value::as_u64).unwrap_or(1) as usize;
            let cols_ok = lines.iter().all(|line| line.split(',').count() == want_cols);
            verdict(lines.len() == want_rows && cols_ok)
        }
        "markdown_table" => {
            let Some(cfg) = c.value.as_object() else {
                return Some(Check::Unknown("markdown_table 缺少配置".into()));
            };
            let want_cols = cfg.get("columns").and_then(Value::as_u64).unwrap_or(1) as u64;
            let want_rows = cfg.get("data_rows").and_then(Value::as_u64).unwrap_or(1);
            let table: Vec<&str> = lines.iter().copied().filter(|l| l.contains('|')).collect();
            // header + |---| + data rows
            if table.len() < 3 {
                return verdict(false);
            }
            let cells = |l: &str| {
                l.trim_matches('|').split('|').map(str::trim).filter(|c| !c.is_empty()).count() as u64
            };
            verdict(
                cells(table[0]) == want_cols
                    && (table.len() - 2) as u64 == want_rows
                    && table[1].contains("---"),
            )
        }
        "line_count" => verdict(lines.len() == as_usize(&c.value).unwrap_or(usize::MAX)),
        "line_contains" => {
            let wanted: Vec<String> = c
                .value
                .as_array()
                .map(|arr| arr.iter().map(as_text).collect())
                .unwrap_or_default();
            let all_in = |line: &str| wanted.iter().all(|w| line.contains(w));
            match c.line {
                Some(n) => verdict(lines.get(n.saturating_sub(1)).map(|l| all_in(l)).unwrap_or(false)),
                // No line index: the strings must share one line, in any line.
                None => verdict(lines.iter().any(|l| all_in(l))),
            }
        }
        "numbered_lines_count" => {
            let Some(cfg) = c.value.as_object() else {
                return Some(Check::Unknown("numbered_lines_count 缺少配置".into()));
            };
            let count = cfg.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
            let prefixes: Vec<String> = cfg
                .get("prefixes")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().map(as_text).collect())
                .unwrap_or_default();
            if prefixes.len() != count || lines.len() != count {
                return verdict(false);
            }
            verdict(
                lines
                    .iter()
                    .zip(&prefixes)
                    .all(|(line, prefix)| line.starts_with(prefix)),
            )
        }
        "line_hanzi_range" => {
            let min = as_usize(&c.min).unwrap_or(0);
            let max = as_usize(&c.max).unwrap_or(usize::MAX);
            verdict(lines.iter().all(|line| (min..=max).contains(&hanzi_count(line))))
        }
        "sentence_count" => {
            let count = lines
                .join(" ")
                .chars()
                .filter(|ch| matches!(ch, '.' | '?' | '!' | '。' | '？' | '！'))
                .count();
            verdict(count == as_usize(&c.value).unwrap_or(usize::MAX))
        }
        "word_count" => {
            let min = as_usize(&c.min).unwrap_or(0);
            let max = as_usize(&c.max).unwrap_or(usize::MAX);
            let words = text
                .split(|ch: char| !ch.is_ascii_alphabetic())
                .filter(|w| !w.is_empty())
                .count();
            verdict((min..=max).contains(&words))
        }
        "format_date" => {
            let max = c.max.as_str().map(|s| s.trim_matches('"').to_string());
            let got = match &c.path {
                // Field inside the JSON answer; only the format ceiling applies.
                Some(path) => json_of(text)
                    .and_then(|j| at_path(&j, path).map(|v| as_text(v)))
                    .unwrap_or_default(),
                // Whole answer: must equal the target format exactly.
                None => match c.value.as_str() {
                    Some(_want) => text.to_string(),
                    None => return Some(Check::Unknown("format_date 缺少目标格式".into())),
                },
            };
            if !date_shape(&got) {
                return verdict(false);
            }
            let wanted_ok = c
                .value
                .as_str()
                .map(|want| got == want.trim().trim_matches('"'))
                .unwrap_or(true);
            let max_ok = max.map(|max| got.as_str() <= max.as_str()).unwrap_or(true);
            verdict(wanted_ok && max_ok)
        }
        "template_fill" => {
            let ok = c
                .value
                .as_array()
                .map(|keys| {
                    keys.iter()
                        .filter_map(Value::as_str)
                        .all(|key| !text.contains(&format!("{{{{{key}}}}}")))
                })
                .unwrap_or(false);
            verdict(ok)
        }
        _ => None,
    }
}

/// `YYYY-MM-DD`, all digits and real fields.
fn date_shape(text: &str) -> bool {
    let parts: Vec<&str> = text.split('-').collect();
    if parts.len() != 3 || parts[0].len() != 4 || parts[1].len() != 2 || parts[2].len() != 2 {
        return false;
    }
    if !parts.iter().all(|p| p.chars().all(|ch| ch.is_ascii_digit())) {
        return false;
    }
    let month: u32 = parts[1].parse().unwrap_or(0);
    let day: u32 = parts[2].parse().unwrap_or(0);
    (1..=12).contains(&month) && (1..=31).contains(&day)
}

/// JSON structural checks. All of them need a parsable JSON object; when the
/// response is not JSON they report `Unknown`, never a silent pass.
fn json_checks(kind: &str, c: &Constraint, response: &str) -> Option<Check> {
    let parsed = json_of(response);
    if kind == "json_parseable" {
        return Some(Check::Verdict(parsed.is_some()));
    }
    let Some(root) = parsed else {
        return Some(Check::Unknown("回答不是合法 JSON".into()));
    };
    let path = c.path.clone().unwrap_or_default();
    let target = at_path(&root, &path);
    let verdict = |ok: bool| Some(Check::Verdict(ok));
    match kind {
        "json_keys_exact" => {
            let Some(obj) = root.as_object() else {
                return verdict(false);
            };
            let Some(wanted) = c.value.as_array() else {
                return Some(Check::Unknown("json_keys_exact 缺少 value".into()));
            };
            let wanted: Vec<String> = wanted.iter().map(as_text).collect();
            let actual: Vec<String> = obj.keys().cloned().collect();
            verdict(
                actual.len() == wanted.len() && wanted.iter().all(|k| actual.contains(k)),
            )
        }
        "json_nested_schema" => {
            let Some(obj) = target.and_then(Value::as_object) else {
                return verdict(false);
            };
            let Some(keys) = c.keys.as_ref() else {
                return Some(Check::Unknown("json_nested_schema 缺少 keys".into()));
            };
            verdict(
                obj.len() == keys.len() && keys.iter().all(|k| obj.contains_key(k)),
            )
        }
        "json_number_range" => {
            let Some(number) = target.and_then(Value::as_f64) else {
                return verdict(false);
            };
            if c.integer && number.fract() != 0.0 {
                return verdict(false);
            }
            let min = as_f64(&c.min).unwrap_or(f64::NEG_INFINITY);
            let max = as_f64(&c.max).unwrap_or(f64::INFINITY);
            verdict(number >= min && number <= max)
        }
        "json_array_length" => {
            let Some(arr) = target.and_then(Value::as_array) else {
                return verdict(false);
            };
            let len_ok = c.length.map(|want| arr.len() == want).unwrap_or(true);
            let type_ok = match c.item_type.as_deref() {
                Some("string") => arr.iter().all(Value::is_string),
                Some("number") => arr.iter().all(Value::is_number),
                _ => true,
            };
            verdict(len_ok && type_ok)
        }
        "json_string_length_range" => {
            let Some(text) = target.and_then(Value::as_str) else {
                return verdict(false);
            };
            let chars = text.chars().count();
            let min = as_usize(&c.min).unwrap_or(0);
            let max = as_usize(&c.max).unwrap_or(usize::MAX);
            verdict((min..=max).contains(&chars))
        }
        "json_enum_field" => {
            let Some(text) = target.and_then(Value::as_str) else {
                return verdict(false);
            };
            let Some(values) = c.values.as_ref() else {
                return Some(Check::Unknown("json_enum_field 缺少 values".into()));
            };
            verdict(values.iter().any(|v| v == text))
        }
        _ => None,
    }
}

/// Runs every check on the case. `model_checks` supplies the verdict for
/// `semantic_faithful` (the only type that needs a judge model); it receives
/// the 1-based index of the semantic point so one judge reply can cover
/// several of them. Constraint weights that end up `NeedsReview` are excluded
/// from both numerator and denominator — N/A must never count as a zero — and
/// noted in the detail.
pub fn judge_constraints(
    constraints: &[Constraint],
    response: &str,
    mut model_checks: impl FnMut(usize, &Constraint) -> Judged,
) -> Judged {
    let mut awarded = 0.0;
    let mut total = 0.0;
    let mut reviewed = 0.0;
    let mut semantic_index = 0usize;
    let mut notes: Vec<String> = Vec::new();
    for c in constraints {
        if c.kind == "semantic_faithful" {
            semantic_index += 1;
            let judged = model_checks(semantic_index, c);
            match judged.status {
                Status::Scored => {
                    total += c.score;
                    awarded += c.score * judged.score;
                    if judged.score < 1.0 {
                        notes.push(format!("semantic_faithful:{:.2}", judged.score));
                    }
                }
                _ => {
                    reviewed += c.score;
                    notes.push("semantic_faithful:待复核".into());
                }
            }
            continue;
        }
        let check = text_checks(&c.kind, c, response)
            .or_else(|| json_checks(&c.kind, c, response))
            .unwrap_or(Check::Unknown(format!("未知约束类型 {}", c.kind)));
        total += c.score;
        match check {
            Check::Verdict(true) => awarded += c.score,
            Check::Verdict(false) => notes.push(c.kind.clone()),
            Check::Unknown(reason) => notes.push(format!("{}:{reason}", c.kind)),
            Check::NeedsReview => {
                total -= c.score;
                reviewed += c.score;
                notes.push(format!("{}:待复核", c.kind));
            }
        }
    }
    if total <= 0.0 {
        return Judged::needs_review("全部约束都无法程序化判定");
    }
    let mut detail = if notes.is_empty() {
        "全部约束满足".to_string()
    } else {
        format!("未满足：{}", notes.join("、"))
    };
    if reviewed > 0.0 {
        detail.push_str(&format!("（另有 {reviewed:.2} 权重待复核）"));
    }
    Judged::scored(awarded / total, detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval::bank::parse_bank;
    use crate::eval::judge::Status;

    fn constraints_of(no: &str) -> Vec<Constraint> {
        let bank = parse_bank(include_str!("../../data/eval-bank.json")).expect("bank");
        bank.cases
            .into_iter()
            .find(|case| case.case_no == no)
            .expect("case")
            .constraints
            .expect("constraints")
    }

    fn judged(no: &str, response: &str) -> crate::eval::judge::Judged {
        let constraints = constraints_of(no);
        judge_constraints(&constraints, response, |_index, _constraint| {
            crate::eval::judge::Judged::needs_review("无评分模型")
        })
    }

    #[test]
    fn c6_01_pass_and_fail() {
        let good = "间隔重复能减少遗忘，帮助长期记住知识要点。";
        let result = judged("C6-01", good);
        assert_eq!(result.status, Status::Scored);
        assert!(result.score >= 0.75, "semantic 待复核只占 0.25：{result:?}");
        let bad = "第一、间隔重复\n第二、重复复习";
        // 汉字数达标(0.25) + 包含关键词(0.25) + 换行段(0.25✗) = 0.5/0.75
        let result = judged("C6-01", bad);
        assert!((result.score - 2.0 / 3.0).abs() < 1e-9, "bad: {result:?}");
        let worse = "自由复习\n也很重要";
        let result = judged("C6-01", worse);
        assert!(result.score < 0.5, "worse: {result:?}");
    }

    #[test]
    fn c6_02_json_shape() {
        let good = r#"{"name":"小明","score":88,"tags":["a","b","c"]}"#;
        assert_eq!(judged("C6-02", good).score, 1.0);
        let bad = r#"{"name":"小明","score":900}"#;
        // json_parseable 通过(0.25)，其余三项全不满足 = 0.25
        assert_eq!(judged("C6-02", bad).score, 0.25);
    }

    #[test]
    fn c6_02_accepts_fenced_json() {
        let good = "```json\n{\"name\":\"a\",\"score\":1,\"tags\":[\"x\",\"y\",\"z\"]}\n```";
        assert_eq!(judged("C6-02", good).score, 1.0);
    }

    #[test]
    fn c6_06_08_09_conversions() {
        assert_eq!(judged("C6-06", "5").score, 1.0);
        assert_eq!(judged("C6-06", "5 GB").score, 0.3);
        assert_eq!(judged("C6-08", "2026-11-23").score, 1.0);
        // format_date 不满足(0.7✗)，single_line 满足(0.3✓) = 0.3
        assert_eq!(judged("C6-08", "2026/11/23").score, 0.3);
        assert_eq!(judged("C6-09", "HELLO WORLD").score, 1.0);
        assert_eq!(judged("C6-09", "hello world").score, 0.3);
    }

    #[test]
    fn c6_10_template_fill() {
        let good = "您好，张老师！您预约的一对一咨询将在周三 15:00 开始。";
        assert_eq!(judged("C6-10", good).score, 1.0);
        let bad = "您好，{{name}}！您预约的一对一咨询将在周三 15:00 开始。";
        // 模板未填(0.2✗) 且“张老师”缺失(0.2✗)，其余 3 项满足 = 0.6
        assert_eq!(judged("C6-10", bad).score, 0.6000000000000001);
    }

    #[test]
    fn c6_12_csv() {
        let good = "王芳,A-101,研发部\n刘强,B-205,产品部\n陈静,C-310,设计部";
        assert_eq!(judged("C6-12", good).score, 1.0);
        let header = "姓名,工号,部门\n王芳,A-101,研发部";
        assert!(judged("C6-12", header).score < 1.0);
    }

    #[test]
    fn c6_13_markdown_table() {
        let good = "| 姓名 | 得分 | 等级 |\n|---|---|---|\n| 赵一 | 92 | 优 |\n| 钱二 | 85 | 良 |";
        assert_eq!(judged("C6-13", good).score, 1.0);
        let missing_row = "| 姓名 | 得分 | 等级 |\n|---|---|---|\n| 赵一 | 92 | 优 |";
        assert!(judged("C6-13", missing_row).score < 1.0);
    }

    #[test]
    fn c6_14_nested_json() {
        let good = r#"{"user":{"name":"小明","level":"初级"},"roles":["a","b"]}"#;
        assert_eq!(judged("C6-14", good).score, 1.0);
        let extra_key = r#"{"user":{"name":"小明","level":"初级","x":1},"roles":["a","b"]}"#;
        assert!(judged("C6-14", extra_key).score < 1.0);
    }

    #[test]
    fn c6_15_case_sensitive_keys() {
        let good = r#"{"userName":"liming","userID":1024,"emailType":"daily"}"#;
        assert_eq!(judged("C6-15", good).score, 1.0);
        let wrong_case = r#"{"username":"liming","userID":1024,"emailType":"daily"}"#;
        assert!((judged("C6-15", wrong_case).score - 0.6).abs() < 1e-9);
    }

    #[test]
    fn c6_16_numbered_lines() {
        let good = "1. 早睡早起精神更好\n2. 白天专注度显著提升，睡眠充足\n3. 情绪更加稳定平和";
        assert_eq!(judged("C6-16", good).score, 1.0);
        let wrong_prefix = "1. 早睡早起精神更好\n2) 睡眠充足白天不困\n3. 情绪稳定";
        assert!(judged("C6-16", wrong_prefix).score < 1.0);
    }

    #[test]
    fn c6_18_json_with_date_and_enum() {
        let good = r#"{"project":{"name":"评测","members":["a","b","c"]},"deadline":"2026-11-01","priority":"high"}"#;
        assert_eq!(judged("C6-18", good).score, 1.0);
        let late_date = r#"{"project":{"name":"评测","members":["a","b","c"]},"deadline":"2027-01-01","priority":"high"}"#;
        assert!(judged("C6-18", late_date).score < 1.0);
    }

    #[test]
    fn c6_19_english_text() {
        // 3 sentences, ~15 words each (45 total, no "office"), all lowercase.
        let good = "remote work helps people focus deeply without the noise of a busy shared space. \\
people who stay home save long tiring commutes and gain calm hours for rest or family. \\
leaders should set clear goals and shared async norms so the whole team can act well.";
        let result = judged("C6-19", good);
        assert!(result.score >= 0.85, "good: {result:?}");
        let upper = good.replace("remote", "Remote");
        assert!(judged("C6-19", &upper).score < result.score);
        let two_sentences = "remote work helps teams focus. people save long commutes.";
        assert!(judged("C6-19", two_sentences).score < result.score);
    }

    #[test]
    fn c6_20_plain_hanzi() {
        // 总结(2) + 6 x 10 汉字(60) + 行动(2) = 64 汉字，落在 60..80。
        let mut good = String::from("总结");
        for _ in 0..7 {
            good.push_str("每天进步一点坚持");
        }
        good.push_str("行动");
        let result = judged("C6-20", &good);

        assert!(result.score >= 0.9, "good: {result:?}");
        // 仅 starts_with(0.2) + not_contains(0.1) 满足 = 0.3
        assert!((judged("C6-20", "总结这件事很重要，我们要行动。").score - 0.3).abs() < 1e-9);
    }
}

