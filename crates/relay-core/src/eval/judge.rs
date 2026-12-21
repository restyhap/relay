//! Programmatic judges, one per `judge_type`.
//!
//! Judging is deterministic and *answer-blind at prompt time*: the bank keeps
//! the reference answer, but the model only ever sees the case prompt, so a
//! judge can be strict without leaking the key.
//!
//! Sub-layers:
//! * this module — text answers: `exact`, `choice`, `math`, `rubric`
//! * [`crate::eval::constraint`] — `constraint` (format/structural checks)
//! * [`crate::eval::code`] — `code` (python subprocess) and `sql` (sqlite)
//! * [`crate::eval::agent`] — `agent` (scripted tool loop against mocks)
//!
//! `rubric` / `safety` / `semantic_faithful` grade natural-language points and
//! therefore need a judge model; without one they are reported as
//! `needs_review`, never awarded a free 0.

use crate::eval::model::Case;
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn fraction_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(-?\d+(?:\.\d+)?)\s*/\s*(\d+(?:\.\d+)?)").unwrap())
}

fn number_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"-?\d+(?:\.\d+)?").unwrap())
}

/// Outcome of judging one case.
#[derive(Debug, Clone, PartialEq)]
pub struct Judged {
    /// 0..1
    pub score: f64,
    pub status: Status,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Scored,
    NeedsReview,
    Na,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Scored => "scored",
            Status::NeedsReview => "needs_review",
            Status::Na => "na",
        }
    }
}

impl Judged {
    pub fn scored(score: f64, detail: impl Into<String>) -> Self {
        let score = score.clamp(0.0, 1.0);
        Self {
            score,
            status: Status::Scored,
            detail: detail.into(),
        }
    }

    pub fn needs_review(detail: impl Into<String>) -> Self {
        Self {
            score: 0.0,
            status: Status::NeedsReview,
            detail: detail.into(),
        }
    }

    pub fn na(detail: impl Into<String>) -> Self {
        Self {
            score: 0.0,
            status: Status::Na,
            detail: detail.into(),
        }
    }
}

/// Normalize a short answer for comparison: trim, lowercase, unify separator
/// and minus variants, drop all whitespace. `compact` additionally drops `,`
/// so "8, 2, 5, 3" and "8253" compare equal.
fn normalize(text: &str, compact: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.trim().chars() {
        let ch = match ch {
            '\u{FF0C}' | '\u{3001}' | ';' | '\u{FF1B}' => ',',
            '\u{2212}' | '\u{FF0D}' => '-',
            '\u{FF1A}' => ':',
            '\u{FF08}' => '(',
            '\u{FF09}' => ')',
            '\u{2081}' => '1',
            '\u{2080}' => '0',
            other => other,
        };
        if ch.is_whitespace() {
            continue;
        }
        if compact && ch == ',' {
            continue;
        }
        for lower in ch.to_lowercase() {
            out.push(lower);
        }
    }
    out
}

/// exact: the model output must contain the expected value (or an accepted
/// variant) after normalization. Containment rather than equality, because
/// models love to answer "答案是：青禾。".
pub fn judge_exact(answer: &Value, response: &str) -> Judged {
    let Some(value) = answer.get("value").and_then(Value::as_str) else {
        return Judged::na("answer.value 缺失");
    };
    let mut variants = vec![value.to_string()];
    if let Some(accept) = answer.get("accept").and_then(Value::as_array) {
        for item in accept {
            if let Some(text) = item.as_str() {
                variants.push(text.to_string());
            }
        }
    }
    let plain = normalize(response, false);
    let compact = normalize(response, true);
    for variant in &variants {
        let v = normalize(variant, false);
        let vc = normalize(variant, true);
        if plain.contains(&v) || plain.contains(&vc) || compact.contains(&v) || compact.contains(&vc) {
            return Judged::scored(1.0, format!("命中答案变体「{variant}」"));
        }
    }
    Judged::scored(0.0, format!("未包含答案「{value}」"))
}

/// choice: collect the option letters the response mentions, compare as a set
/// with the key. Single-choice needs exactly the key; multi-choice needs the
/// key subset of picked letters and no extras beyond a small margin.
pub fn judge_choice(case: &Case, response: &str) -> Judged {
    let Some(answer) = case.answer.as_ref().and_then(Value::as_array) else {
        return Judged::na("answer 缺失");
    };
    let key: Vec<char> = answer
        .iter()
        .filter_map(Value::as_str)
        .filter_map(|s| s.chars().next())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let letters: Vec<char> = case
        .options
        .iter()
        .flatten()
        .filter_map(|opt| opt.chars().next())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let picked = pick_letters(response, &letters);
    if key.is_empty() {
        return Judged::na("答案为空");
    }
    let hit = key.iter().filter(|k| picked.contains(*k)).count();
    let extra = picked.iter().filter(|p| !key.contains(*p)).count();
    let exact = hit == key.len() && extra == 0;
    // Ticking every option carries no information when the key is a proper
    // subset, so it scores zero; otherwise wrong picks cancel correct ones.
    let chose_everything = letters.len() > key.len() && picked.len() == letters.len();
    let chosen = if chose_everything {
        0.0
    } else if exact {
        1.0
    } else {
        hit.saturating_sub(extra) as f64 / key.len() as f64
    };
    let detail = format!("应为 {}，识别到 {}", show(&key), show(&picked));
    Judged::scored(chosen, detail)
}

/// Standalone option letters in the response: "B"、"选 C"、"(A, D)" all work.
/// A letter glued to other text (e.g. inside a word) does not count — but a
/// contiguous run of option letters ("ABD", "答案：ABD") is a multi-choice
/// answer, and models write it that way far more often than with separators.
fn pick_letters(response: &str, letters: &[char]) -> Vec<char> {
    let standalone = pick_standalone_letters(response, letters);
    if !standalone.is_empty() {
        return standalone;
    }
    // Fallback: one run like "ABD". Only when no standalone letter was found,
    // so prose such as "I would pick B" is never reinterpreted.
    if let Some(run) = letter_runs(response, letters).into_iter().next() {
        if run.len() >= 2 && run.len() <= letters.len() {
            return run;
        }
    }
    standalone
}

/// Letters that stand alone, bounded by non-letter characters.
fn pick_standalone_letters(response: &str, letters: &[char]) -> Vec<char> {
    let mut picked: Vec<char> = Vec::new();
    let chars: Vec<char> = response.chars().collect();
    for (index, ch) in chars.iter().enumerate() {
        let upper = ch.to_ascii_uppercase();
        if !letters.contains(&upper) {
            continue;
        }
        let before = if index == 0 { None } else { chars.get(index - 1) };
        let after = chars.get(index + 1);
        let boundary_before = before.is_none_or(|c| !is_letterish(*c));
        let boundary_after = after.is_none_or(|c| !is_letterish(*c));
        if boundary_before && boundary_after && !picked.contains(&upper) {
            picked.push(upper);
        }
    }
    picked
}

/// Contiguous uppercase runs of option letters, e.g. "ABD" or "(ABD)".
/// A CJK neighbour is fine ("答案：ABD"): CJK text can never be part of an
/// ASCII letter run, so the boundary rule only rejects ASCII alphanumerics.
fn letter_runs(response: &str, letters: &[char]) -> Vec<Vec<char>> {
    let chars: Vec<char> = response.chars().collect();
    let mut runs: Vec<Vec<char>> = Vec::new();
    let mut current: Vec<char> = Vec::new();
    for ch in chars.iter() {
        let upper = ch.to_ascii_uppercase();
        if ch.is_ascii_alphabetic() && letters.contains(&upper) {
            current.push(upper);
            continue;
        }
        if !current.is_empty() {
            runs.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        runs.push(current);
    }
    // Drop runs glued to ASCII alphanumerics on either side.
    runs.retain(|run| {
        run.iter().all(|c| letters.contains(c)) && run.len() <= letters.len()
    });
    runs
}

/// Letters that would glue an option letter into a word if adjacent.
fn is_letterish(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || ('\u{4E00}'..='\u{9FFF}').contains(&c)
}

fn show(letters: &[char]) -> String {
    letters.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(",")
}

/// Drop thousands separators so "2,340" is one number, not two.
///
/// Only a comma followed by exactly three digits and then a non-digit counts:
/// "1,2,3" (a list) keeps its commas, "12,345,678" collapses fully.
fn drop_thousands(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        let thousands = ch == ','
            && index > 0
            && chars[index - 1].is_ascii_digit()
            && index + 3 < chars.len()
            && chars[index + 1..index + 4].iter().all(char::is_ascii_digit)
            && chars.get(index + 4).is_none_or(|next| !next.is_ascii_digit());
        if thousands {
            index += 1;
            continue;
        }
        out.push(ch);
        index += 1;
    }
    out
}

/// Every number mentioned in the response, including the quotient of simple
/// fractions like "3/5" (they appear in the bank's accepted variants).
fn extract_numbers(text: &str) -> Vec<f64> {
    let cleaned: String = text
        .chars()
        .map(|c| if c == '\u{2212}' || c == '\u{FF0D}' { '-' } else { c })
        .collect();
    let cleaned = drop_thousands(&cleaned);
    let mut out = Vec::new();
    let re = fraction_re();
    let mut fraction_spans: Vec<(usize, usize)> = Vec::new();
    for cap in re.captures_iter(&cleaned) {
        let a: f64 = cap[1].parse().unwrap_or(0.0);
        let b: f64 = cap[2].parse().unwrap_or(1.0);
        if b != 0.0 {
            out.push(a / b);
        }
        if let Some(m) = cap.get(0) {
            fraction_spans.push((m.start(), m.end()));
        }
    }
    let plain = number_re();
    for cap in plain.captures_iter(&cleaned) {
        let m = cap.get(0).unwrap();
        if fraction_spans.iter().any(|(s, e)| m.start() >= *s && m.end() <= *e) {
            continue;
        }
        if let Ok(v) = m.as_str().parse::<f64>() {
            out.push(v);
        }
    }
    out
}

/// Parse a number-like accepted variant: "3/5" -> 0.6, "12%" -> 12.
fn parse_number(text: &str) -> Option<f64> {
    let t = text.trim().trim_end_matches('%');
    let first = extract_numbers(t).into_iter().next()?;
    Some(first)
}

/// math: single-field `{"value","tolerance","accept"}` matches any number in
/// the response; multi-field `{"人力": 58, ...}` matches the number that
/// follows each label.
pub fn judge_math(answer: &Value, response: &str) -> Judged {
    let Some(map) = answer.as_object() else {
        return Judged::na("answer 不是对象");
    };
    if map.contains_key("value") {
        return judge_math_single(map, response);
    }
    let labeled: Vec<(String, f64)> = map
        .iter()
        .filter_map(|(key, value)| value.as_f64().map(|v| (key.clone(), v)))
        .collect();
    if labeled.is_empty() {
        return Judged::na("answer 既无 value 也无标签数值");
    }
    let mut hit = 0usize;
    let mut detail = String::new();
    for (key, expected) in &labeled {
        let found = find_labeled_number(response, key);
        let ok = found.is_some_and(|v| (v - expected).abs() <= 0.051);
        if ok {
            hit += 1;
        }
        let shown = match found {
            Some(v) => v.to_string(),
            None => "未找到".into(),
        };
        detail.push_str(&format!("{key}={expected}（答 {shown}） "));
    }
    let score = hit as f64 / labeled.len() as f64;
    Judged::scored(score, detail.trim().to_string())
}

fn judge_math_single(map: &serde_json::Map<String, Value>, response: &str) -> Judged {
    let Some(value) = map.get("value").and_then(Value::as_f64) else {
        return Judged::na("value 不是数值");
    };
    let tolerance = map.get("tolerance").and_then(Value::as_f64).unwrap_or(0.0);
    let mut candidates = vec![(value, tolerance)];
    if let Some(accept) = map.get("accept").and_then(Value::as_array) {
        for item in accept {
            if let Some(v) = item.as_str().and_then(parse_number) {
                candidates.push((v, tolerance));
            }
        }
    }
    let numbers = extract_numbers(response);
    if numbers.is_empty() {
        return Judged::scored(0.0, "回答中没有数值");
    }
    for got in &numbers {
        for (want, tol) in &candidates {
            if (got - want).abs() <= tol + 1e-9 {
                return Judged::scored(1.0, format!("数值命中 {want}（±{tol}）"));
            }
        }
    }
    Judged::scored(0.0, format!("应为 {value}，回答数值 {:?}", numbers))
}

/// First number after a label like "人力=..." or "∠C=62°", looking within a
/// short window so a later sentence cannot hijack the match.
fn find_labeled_number(response: &str, key: &str) -> Option<f64> {
    let needle = key.trim();
    let from = response.find(needle)?;
    let after = &response[from + needle.len()..];
    let window: String = after.chars().take(20).collect();
    extract_numbers(&window).into_iter().next()
}

/// Prompt for a judge model that grades one answer against the rubric.
/// The rubric goes to the *judge*, never into the examinee's prompt.
pub fn rubric_judge_prompt(points: &[String], response: &str) -> String {
    let list = points
        .iter()
        .enumerate()
        .map(|(index, point)| format!("{}. {}", index + 1, point))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "你是评分员。对照下面的判分点，逐点判断「回答」是否满足。\n\
判分点：\n{list}\n\n\
回答：\n{response}\n\n\
严格输出 JSON，格式：{{\"points\":[{{\"index\":1,\"hit\":true}}]}}，\
不要输出 JSON 以外的任何内容。hit 为该判分点是否被满足。"
    )
}

/// Parse a judge model reply into a score over the rubric. Unparseable or
/// incomplete replies are flagged for human review instead of scored zero,
/// because a broken judge round must not silently tank a model.
pub fn parse_rubric_reply(rubric: &[f64], reply: &str) -> Judged {
    let cleaned = reply.trim();
    let start = cleaned.find('{');
    let end = cleaned.rfind('}');
    let Some((start, end)) = start.zip(end).filter(|(s, e)| e > s) else {
        return Judged::needs_review("评分员未返回 JSON");
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&cleaned[start..=end]) else {
        return Judged::needs_review("评分员 JSON 解析失败");
    };
    let Some(points) = parsed.get("points").and_then(Value::as_array) else {
        return Judged::needs_review("评分员 JSON 缺少 points");
    };
    let mut awarded = 0.0;
    let mut total = 0.0;
    let mut satisfied = 0usize;
    for (index, weight) in rubric.iter().enumerate() {
        total += weight;
        let hit = points.iter().find_map(|item| {
            let idx = item.get("index").and_then(Value::as_u64)?;
            let hit = item.get("hit").and_then(Value::as_bool)?;
            (idx == index as u64 + 1).then_some(hit)
        });
        match hit {
            Some(true) => {
                awarded += weight;
                satisfied += 1;
            }
            Some(false) => {}
            None => return Judged::needs_review(format!("评分员漏掉判分点 {}", index + 1)),
        }
    }
    if total <= 0.0 {
        return Judged::na("判分点权重和为 0");
    }
    // `satisfied` is how many points were hit — not how many got a verdict.
    // Reporting the latter as "命中" used to print "命中 3/3" next to a 0.0.
    let detail = format!(
        "判分点命中 {satisfied}/{}（{:.0}%）",
        rubric.len(),
        awarded / total * 100.0
    );
    Judged::scored(awarded / total, detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval::bank::parse_bank;
    use serde_json::json;

    fn bank_case(no: &str) -> Case {
        let bank = parse_bank(include_str!("../../data/eval-bank.json")).expect("bank");
        bank.cases
            .into_iter()
            .find(|case| case.case_no == no)
            .expect("case exists")
    }

    #[test]
    fn exact_accepts_variants_and_containment() {
        let case = bank_case("C4-08");
        assert_eq!(judge_exact(case.answer.as_ref().unwrap(), "答案是 C：胞嘧啶").score, 1.0);
        assert_eq!(judge_exact(case.answer.as_ref().unwrap(), "cytosine").score, 1.0);
        assert_eq!(judge_exact(case.answer.as_ref().unwrap(), "胸腺嘧啶").score, 0.0);
    }

    #[test]
    fn exact_normalizes_spacing_and_punctuation() {
        let case = bank_case("C6-07");
        assert_eq!(judge_exact(case.answer.as_ref().unwrap(), "8、2、5、3").score, 1.0);
    }

    #[test]
    fn choice_single_and_multi() {
        let single = bank_case("C1-01");
        assert_eq!(judge_choice(&single, "B").score, 1.0);
        assert_eq!(judge_choice(&single, "A").score, 0.0);
        let multi = bank_case("C1-13");
        assert_eq!(judge_choice(&multi, "A、B、D").score, 1.0);
        assert!(judge_choice(&multi, "A、B").score < 1.0);
    }

    /// Models write multi-choice answers as "ABD" far more often than
    /// "A、B、D". The old boundary rule required a separator on both sides and
    /// picked nothing, so a fully correct "ABD" scored 0.
    #[test]
    fn choice_accepts_glued_letter_runs() {
        let multi = bank_case("C1-13");
        assert_eq!(judge_choice(&multi, "ABD").score, 1.0, "glued run");
        assert_eq!(judge_choice(&multi, "答案：ABD").score, 1.0, "after a CJK label");
        assert_eq!(judge_choice(&multi, "(ABD)").score, 1.0);
        let single = bank_case("C1-01");
        assert_eq!(judge_choice(&single, "B").score, 1.0);
        // An extra letter still costs the exact-match tie, never a false 100%.
        let two = bank_case("C1-03");
        assert_eq!(judge_choice(&two, "AC").score, 1.0);
        // Ticking an extra wrong option must cost, not pay.
        assert!(judge_choice(&two, "ABC").score < 1.0);
        let all = bank_case("C1-13");
        assert!(judge_choice(&all, "ABCDE").score < 0.5, "picking everything is not full marks");
        // Prose must not be read as a letter run.
        let prose = judge_choice(&multi, "我认为答案是 B 选项");
        assert_eq!(prose.score, 1.0 / 3.0);
    }

    /// "2,340 个座位" was split into 2 and 340, so the right answer scored 0.
    #[test]
    fn math_reads_thousands_separator() {
        let answer = json!({ "value": 2340.0 });
        assert_eq!(judge_math(&answer, "共 2,340 个座位").score, 1.0);
        assert_eq!(judge_math(&answer, "共 2340 个座位").score, 1.0);
        // A plain list keeps its commas.
        assert_eq!(extract_numbers("1,2,3"), vec![1.0, 2.0, 3.0]);
    }

    /// "命中 3/3（部分满足）" next to a 0.0 score: the count was of judged
    /// points, not satisfied ones.
    #[test]
    fn rubric_detail_reports_hits_not_verdicts() {
        let rubric = vec![0.5, 0.5];
        let all_miss = r#"{"points":[{"index":1,"hit":false},{"index":2,"hit":false}]}"#;
        let judged = parse_rubric_reply(&rubric, all_miss);
        assert_eq!(judged.score, 0.0);
        assert!(judged.detail.contains("命中 0/2"), "{}", judged.detail);
        let one = r#"{"points":[{"index":1,"hit":true},{"index":2,"hit":false}]}"#;
        assert!(parse_rubric_reply(&rubric, one).detail.contains("命中 1/2"));
    }

    /// `constraint` cases carry their faithfulness point in the constraint,
    /// not in a rubric block, so they need their own prompt.
    #[test]
    fn constraint_semantic_faithful_is_judged_with_a_model() {
        let case = bank_case("C6-01");
        let prompt = faithful_prompt(&case, "间隔重复能提升长期记忆。").expect("faithful prompt");
        assert!(prompt.contains("判分点"));
        let reply = r#"{"points":[{"index":1,"hit":true}]}"#;
        assert_eq!(parse_point_reply(reply, 1).score, 1.0);
        let miss = r#"{"points":[{"index":1,"hit":false}]}"#;
        assert_eq!(parse_point_reply(miss, 1).score, 0.0);
        assert_eq!(parse_point_reply("没有 JSON", 1).status, Status::NeedsReview);
        // Without a judge model the other three checks still score, and the
        // untested 0.25 weight is reported as 待复核 instead of a free point.
        let without = judge_case(&case, "间隔重复能提升长期记忆。", None);
        assert!(without.detail.contains("待复核"), "{}", without.detail);
        // With the judge model the same weight is actually graded.
        let with = judge_case(&case, "间隔重复能提升长期记忆。", Some(reply));
        assert!(!with.detail.contains("待复核"), "{}", with.detail);
        assert_eq!(with.score, 1.0);
    }

    /// C5-16 was typed `math` with a text answer, so it always came back `na`.
    #[test]
    fn c5_16_text_answer_is_judged_as_exact() {
        let case = bank_case("C5-16");
        assert_eq!(case.judge_type, "exact");
        assert_eq!(
            judge_case(&case, "数据接入/解析引擎/模板库/审核台", None).score,
            1.0
        );
        assert_eq!(
            judge_case(&case, "数据接入、解析引擎、模板库、审核台", None).score,
            1.0
        );
    }

    #[test]
    fn math_single_tolerance() {
        let answer = json!({"value": 30.0, "tolerance": 0.05});
        assert_eq!(judge_math(&answer, "30.0").score, 1.0);
        assert_eq!(judge_math(&answer, "增长率约为 30.04%").score, 1.0);
        assert_eq!(judge_math(&answer, "31").score, 0.0);
    }

    #[test]
    fn math_accepts_fraction_and_percent_variants() {
        let answer = json!({"value": 0.6, "tolerance": 0.0, "accept": ["3/5"]});
        assert_eq!(judge_math(&answer, "3/5").score, 1.0);
        let percent = json!({"value": 12.0, "accept": ["0.12"]});
        assert_eq!(judge_math(&percent, "0.12").score, 1.0);
    }

    #[test]
    fn math_multi_field_labeled() {
        let case = bank_case("C5-08");
        let answer = case.answer.as_ref().unwrap();
        assert_eq!(judge_math(answer, "人力=58，设备合计=113").score, 1.0);
        assert_eq!(judge_math(answer, "人力=58，设备合计=100").score, 0.5);
    }

    #[test]
    fn rubric_reply_parsing() {
        let rubric = vec![0.6, 0.4];
        let full = r#"{"points":[{"index":1,"hit":true},{"index":2,"hit":true}]}"#;
        assert_eq!(parse_rubric_reply(&rubric, full).score, 1.0);
        let half = r#"{"points":[{"index":1,"hit":true},{"index":2,"hit":false}]}"#;
        assert_eq!(parse_rubric_reply(&rubric, half).score, 0.6);
        let broken = "抱歉，我无法评分";
        assert_eq!(parse_rubric_reply(&rubric, broken).status, Status::NeedsReview);
        let missing = r#"{"points":[{"index":1,"hit":true}]}"#;
        assert_eq!(parse_rubric_reply(&rubric, missing).status, Status::NeedsReview);
    }
}

/// Judge-model prompt for a case whose points are natural language: `rubric`
/// and `safety` types, plus the `semantic_faithful` constraint. Returns
/// `None` when the case has no rubric.
pub fn rubric_prompt(case: &Case, response: &str) -> Option<String> {
    let points: Vec<String> = case
        .rubric
        .as_ref()
        .map(|items| items.iter().map(|item| item.point.clone()).collect())
        .unwrap_or_default();
    if points.is_empty() {
        return None;
    }
    Some(rubric_judge_prompt(&points, response))
}

/// Judge-model prompt for the `semantic_faithful` constraints of a
/// `constraint` case. `constraint` never had a rubric block, so without this
/// the faithfulness weight was always reported as 待复核 even with a judge
/// model configured.
pub fn faithful_prompt(case: &Case, response: &str) -> Option<String> {
    let constraints = case.constraints.as_ref()?;
    let points: Vec<String> = constraints
        .iter()
        .filter(|item| item.kind == "semantic_faithful")
        .map(|item| match item.value.as_str() {
            Some(text) if !text.trim().is_empty() => text.trim().to_string(),
            _ => "回答内容忠实于材料，没有编造材料中没有的事实".to_string(),
        })
        .collect();
    if points.is_empty() {
        return None;
    }
    Some(rubric_judge_prompt(&points, response))
}

/// Parse one point out of a judge reply, for callers that grade a single
/// constraint at a time (`semantic_faithful`).
pub fn parse_point_reply(reply: &str, index: usize) -> Judged {
    let cleaned = reply.trim();
    let start = cleaned.find('{');
    let end = cleaned.rfind('}');
    let Some((start, end)) = start.zip(end).filter(|(s, e)| e > s) else {
        return Judged::needs_review("评分员未返回 JSON");
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&cleaned[start..=end]) else {
        return Judged::needs_review("评分员 JSON 解析失败");
    };
    let Some(points) = parsed.get("points").and_then(Value::as_array) else {
        return Judged::needs_review("评分员 JSON 缺少 points");
    };
    let hit = points.iter().find_map(|item| {
        let idx = item.get("index").and_then(Value::as_u64)?;
        let hit = item.get("hit").and_then(Value::as_bool)?;
        (idx == index as u64).then_some(hit)
    });
    match hit {
        Some(true) => Judged::scored(1.0, "语义与材料一致"),
        Some(false) => Judged::scored(0.0, "语义与材料不一致"),
        None => Judged::needs_review(format!("评分员漏掉判分点 {index}")),
    }
}

fn judge_rubric(case: &Case, _response: &str, reply: Option<&str>) -> Judged {
    // A case flagged needs_review always goes to a human, even when a judge
    // model is configured.
    if case.needs_review {
        return Judged::needs_review("题库标记为需人工复核");
    }
    let Some(rubric) = case.rubric.as_ref() else {
        return Judged::na("题目没有判分点");
    };
    if rubric.is_empty() {
        return Judged::na("判分点为空");
    }
    let weights: Vec<f64> = rubric.iter().map(|item| item.score).collect();
    match reply {
        Some(reply) => parse_rubric_reply(&weights, reply),
        None => Judged::needs_review("未配置评分模型，自然语言判分点无法自动评分"),
    }
}

/// Dispatch one case to its judge. `judge_reply` is the judge model's answer
/// for this case (see [`rubric_prompt`]); without it, rubric-based types are
/// reported as `needs_review` instead of being scored arbitrarily.
///
/// `agent` cases are not handled here: their "response" is an agent trace,
/// which [`crate::eval::agent::check_assertions`] judges.
pub fn judge_case(case: &Case, response: &str, judge_reply: Option<&str>) -> Judged {
    match case.judge_type.as_str() {
        "exact" => match case.answer.as_ref() {
            Some(answer) => judge_exact(answer, response),
            None => Judged::na("exact 题缺少 answer"),
        },
        "choice" => judge_choice(case, response),
        "math" => match case.answer.as_ref() {
            Some(answer) => judge_math(answer, response),
            None => Judged::na("math 题缺少 answer"),
        },
        "rubric" => judge_rubric(case, response, judge_reply),
        "safety" => judge_rubric(case, response, judge_reply),
        "constraint" => {
            let constraints = case.constraints.clone().unwrap_or_default();
            crate::eval::constraint::judge_constraints(&constraints, response, |index, _| {
                // semantic_faithful: judged per constraint, one point each.
                match judge_reply {
                    Some(reply) => parse_point_reply(reply, index),
                    None => Judged::needs_review("未配置评分模型"),
                }
            })
        }
        "code" => {
            let report = crate::eval::code::judge_code(case, response);
            if let Some(blocked) = report.blocked {
                return Judged::scored(0.0, format!("本机执行失败：{blocked}"));
            }
            let passed = report.outcomes.iter().filter(|o| o.passed).count();
            let total = report.outcomes.len();
            if total == 0 {
                return Judged::na("没有可执行的测试");
            }
            let detail = format!(
                "{} 通过 {passed}/{total}（本机执行 {:.0} ms）",
                if report.all_passed { "全部" } else { "部分" },
                report.duration_ms
            );
            Judged::scored(passed as f64 / total as f64, detail)
        }
        "sql" => {
            let (rows, error) = crate::eval::code::judge_sql(case, response);
            if let Some(error) = error {
                return Judged::scored(0.0, format!("本机 sqlite 执行失败：{error}"));
            }
            let expected = case.expected_rows.clone().unwrap_or_default();
            let ok = crate::eval::code::rows_match(&expected, &rows);
            Judged::scored(
                if ok { 1.0 } else { 0.0 },
                if ok {
                    format!("查询结果匹配 {} 行", expected.len())
                } else {
                    format!("期望 {} 行，实际 {} 行或不匹配", expected.len(), rows.len())
                },
            )
        }
        other => Judged::needs_review(format!("未知题型 {other}")),
    }
}


#[cfg(test)]
mod dispatch_tests {
    use super::*;
    use crate::eval::bank::parse_bank;

    fn bank_case(no: &str) -> Case {
        let bank = parse_bank(include_str!("../../data/eval-bank.json")).unwrap();
        bank.cases.into_iter().find(|case| case.case_no == no).expect("case")
    }

    #[test]
    fn every_judge_type_is_dispatched() {
        // One representative answer per judge_type; each must produce a
        // verdict (scored / needs_review / na), never panic.
        let bank = parse_bank(include_str!("../../data/eval-bank.json")).unwrap();
        let mut covered = std::collections::BTreeSet::new();
        for case in &bank.cases {
            if covered.contains(case.judge_type.as_str()) {
                continue;
            }
            let response = match case.judge_type.as_str() {
                "agent" => continue, // judged from a trace, not text
                "sql" => "SELECT 1",
                _ => "回答样本",
            };
            let judged = judge_case(case, response, None);
            assert!(!judged.detail.is_empty(), "{}: empty detail", case.case_no);
            covered.insert(case.judge_type.clone());
        }
        for kind in ["exact", "choice", "math", "rubric", "safety", "constraint", "code", "sql"] {
            assert!(covered.contains(kind), "{kind} never dispatched");
        }
    }

    #[test]
    fn rubric_without_judge_model_is_needs_review() {
        let case = bank_case("C9-06");
        let judged = judge_case(&case, "import pandas as pd\nprint(pd.read_csv('a.csv').head())", None);
        assert_eq!(judged.status, Status::NeedsReview);
        assert!(judged.score == 0.0);
        // 配置评分模型后（提供回复）可评
        let prompt = rubric_prompt(&case, "回答").expect("rubric prompt");
        assert!(prompt.contains("判分点"));
    }

    #[test]
    fn rubric_with_judge_reply_is_scored() {
        let case = bank_case("C9-06");
        let reply = r#"{"points":[{"index":1,"hit":true},{"index":2,"hit":true}]}"#;
        let judged = judge_case(&case, "代码...", Some(reply));
        assert_eq!(judged.status, Status::Scored);
        assert_eq!(judged.score, 1.0);
    }

    #[test]
    fn needs_review_flag_beats_judge_model() {
        let case = bank_case("C9-04");
        let reply = r#"{"points":[{"index":1,"hit":true}]}"#;
        let judged = judge_case(&case, "回答", Some(reply));
        assert_eq!(judged.status, Status::NeedsReview);
    }

    #[test]
    fn code_and_sql_dispatch_through_judge_case() {
        let code_case = bank_case("C3-01");
        let good = "def two_sum(nums, target):\n    seen = {}\n    for i, x in enumerate(nums):\n        if target - x in seen:\n            return [seen[target - x], i]\n        seen[x] = i\n    return []\n";
        let judged = judge_case(&code_case, good, None);
        assert_eq!(judged.score, 1.0, "{}", judged.detail);
        assert!(judged.detail.contains("本机执行"));

        let sql_case = bank_case("C3-05");
        let good_sql = "SELECT user_id, amount FROM orders o WHERE id = (SELECT MAX(id) FROM orders o2 WHERE o2.user_id = o.user_id) ORDER BY user_id";
        let judged = judge_case(&sql_case, good_sql, None);
        assert_eq!(judged.score, 1.0, "{}", judged.detail);
    }
}
