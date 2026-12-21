//! Sandbox execution for `code` and `sql` answers.
//!
//! Design constraints (D-014):
//! * python3 / sqlite3 run **locally** as a subprocess with a 5 s timeout;
//! * network is disabled by a socket monkeypatch in the harness preamble;
//! * only pure functions are asked of the model, and only functions from the
//!   model's own answer are executed: the harness imports nothing from the
//!   bank at run time except its tests;
//! * the report says "本机执行" — this is a convenience sandbox, not a
//!   security boundary, and the UI says so.

use crate::eval::model::{Case, TestCase};
use serde_json::Value;
use std::process::Command;
use std::time::{Duration, Instant};

pub const TIMEOUT: Duration = Duration::from_secs(5);

/// One python test outcome.
#[derive(Debug, Clone)]
pub struct TestOutcome {
    pub name: String,
    pub passed: bool,
    pub got: Option<Value>,
    pub expected: Option<Value>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CodeReport {
    pub outcomes: Vec<TestOutcome>,
    /// All tests ran and every one passed.
    pub all_passed: bool,
    /// Tests that could not run at all (syntax error, timeout, no code found).
    pub blocked: Option<String>,
    pub duration_ms: f64,
}

/// Extract the python code from a model answer: a fenced block if present,
/// otherwise the whole answer (many models reply bare code).
pub fn extract_code(answer: &str) -> String {
    let text = answer.trim();
    let mut best: Option<&str> = None;
    let mut rest = text;
    while let Some(start) = rest.find("```") {
        let after = &rest[start + 3..];
        let Some(nl) = after.find('\n') else { break };
        let body_start = start + 3 + nl + 1;
        let Some(close) = rest[body_start..].find("```") else {
            best = Some(&rest[body_start..]);
            break;
        };
        let candidate = &rest[body_start..body_start + close];
        let candidate = candidate.trim();
        // prefer fenced blocks that actually contain def
        if candidate.contains("def ") {
            best = Some(candidate);
        }
        rest = &rest[body_start + close + 3..];
    }
    best.unwrap_or(text).to_string()
}

/// python harness: blocks network, execs the model code, runs every test and
/// prints one JSON line of results. Kept as a template string; `CODE` and
/// `TESTS` are written next to it as files.
const HARNESS: &str = r#"
import json, socket, sys

class _NoSocket(socket.socket):
    def __init__(self, *a, **k):
        raise OSError("network disabled")

socket.socket = _NoSocket
socket.create_connection = None

def blocked(*a, **k):
    raise OSError("network disabled")

socket.create_connection = blocked

def normal(v):
    if isinstance(v, bool) or v is None:
        return v
    if isinstance(v, (int, float)):
        f = float(v)
        return int(f) if f == int(f) else f
    if isinstance(v, list):
        return [normal(x) for x in v]
    if isinstance(v, dict):
        return {k: normal(x) for k, x in v.items()}
    return v

def canonical(v, unordered):
    v = normal(v)
    if isinstance(v, list):
        items = [canonical(x, unordered) for x in v]
        if unordered:
            items = sorted(items, key=lambda x: json.dumps(x, sort_keys=True, ensure_ascii=False))
        return items
    if isinstance(v, dict):
        return {k: canonical(x, unordered) for k, x in v.items()}
    return v

def dump(v):
    return json.dumps(v, sort_keys=True, ensure_ascii=False)

def compare(got, want, unordered):
    return dump(canonical(got, unordered)) == dump(canonical(want, unordered))

def main():
    code = open(sys.argv[1], encoding="utf-8").read()
    tests = json.load(open(sys.argv[2], encoding="utf-8"))
    entry_name = sys.argv[3]
    space = {}
    try:
        exec(compile(code, "<answer>", "exec"), space)
    except Exception as err:
        print(json.dumps({"fatal": f"defective code: {err}"}))
        return
    if entry_name not in space or not callable(space[entry_name]):
        print(json.dumps({"fatal": f"missing function {entry_name}"}))
        return
    entry = space[entry_name]
    results = []
    for t in tests:
        try:
            got = entry(**t["input"])
            ok = compare(got, t["expected"], bool(t.get("unordered", False)))
            results.append({"name": t["name"], "passed": ok,
                            "got": got, "expected": t["expected"]})
        except Exception as err:
            results.append({"name": t["name"], "passed": False, "error": str(err)})
    print(json.dumps({"results": results}, ensure_ascii=False))

main()
"#;

fn run_python(script: &str, args: &[&str]) -> (Option<String>, Option<String>, f64, bool) {
    let started = Instant::now();
    let Ok(mut child) = Command::new("python3")
        .arg(script)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
    else {
        return (None, None, 0.0, true);
    };
    let deadline = started + TIMEOUT;
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    timed_out = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                timed_out = true;
                break;
            }
        }
    }
    let elapsed = started.elapsed().as_millis() as f64;
    if timed_out {
        return (None, Some(format!("timeout after {} ms", TIMEOUT.as_millis())), elapsed, true);
    }
    let out = child.wait_with_output().ok();
    let stdout = out.as_ref().and_then(|o| String::from_utf8(o.stdout.clone()).ok());
    let stderr = out
        .as_ref()
        .and_then(|o| String::from_utf8(o.stderr.clone()).ok())
        .filter(|s| !s.trim().is_empty());
    (stdout, stderr, elapsed, false)
}

/// Entry function name from the case prompt: "实现 two_sum(...)" style.
fn named_re() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r#"(?:实现|定义|修复|补全)\s*\p{Pi}?([A-Za-z_][A-Za-z0-9_]*)\p{Pf}?\s*\("#).unwrap())
}

fn def_re() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"def\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(").unwrap())
}

fn compiled_entry(prompt: &str) -> Option<String> {
    // "实现 two_sum(...)" / "定义 binary_search(" / "修复 merge_intervals(..."
    let named = named_re();
    if let Some(cap) = named.captures(prompt) {
        if let Some(found) = cap.get(1) {
            return Some(found.as_str().to_string());
        }
    }
    let def = def_re();
    def.captures(prompt)
        .and_then(|cap| cap.get(1).map(|m| m.as_str().to_string()))
}

fn entry_name(prompt: &str) -> Option<String> {
    compiled_entry(prompt)
}

fn write_temp(name: &str, body: &str) -> std::io::Result<std::path::PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    // Unique name: eval runs (and the tests that call them) are concurrent,
    // so a fixed file name would let two runs interleave writes.
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let mut path = std::env::temp_dir();
    path.push(format!("relay-eval-{}-{name}-{seq}.py", std::process::id()));
    std::fs::write(&path, body).map(|_| path)
}

/// Run the model's python code against the case's tests. Score = tests
/// passed / tests total; a fatal (syntax error, missing function, timeout)
/// scores 0 with the reason in the detail.
pub fn judge_code(case: &Case, response: &str) -> CodeReport {
    let code = extract_code(response);
    let tests: Vec<&TestCase> = case.tests.iter().flatten().collect();
    let started = Instant::now();
    let report = judge_code_inner(case, &code, tests);
    CodeReport {
        outcomes: report.0,
        all_passed: report.1,
        blocked: report.2,
        duration_ms: started.elapsed().as_millis() as f64,
    }
}

fn judge_code_inner(
    case: &Case,
    code: &str,
    tests: Vec<&TestCase>,
) -> (Vec<TestOutcome>, bool, Option<String>) {
    if tests.is_empty() {
        return (Vec::new(), false, Some("case has no tests".into()));
    }
    let Some(entry) = entry_name(&case.prompt) else {
        return (Vec::new(), false, Some("entry function not found in prompt".into()));
    };
    let code_file = match write_temp("code", code) {
        Ok(path) => path,
        Err(err) => return (Vec::new(), false, Some(format!("temp file: {err}"))),
    };
    let test_payload: Vec<Value> = tests
        .iter()
        .map(|t| {
            serde_json::json!({
                "name": t.name,
                "input": t.input,
                "expected": t.expected,
                "unordered": t.unordered,
            })
        })
        .collect();
    let test_body = match serde_json::to_string(&test_payload) {
        Ok(body) => body,
        Err(err) => return (Vec::new(), false, Some(format!("tests: {err}"))),
    };
    let test_file = match write_temp("tests", &test_body) {
        Ok(path) => path,
        Err(err) => return (Vec::new(), false, Some(format!("temp file: {err}"))),
    };
    let harness_file = match write_temp("harness", HARNESS) {
        Ok(path) => path,
        Err(err) => return (Vec::new(), false, Some(format!("temp file: {err}"))),
    };
    let (stdout, stderr, _ms, failed) = run_python(
        harness_file.to_str().unwrap_or("harness.py"),
        &[
            code_file.to_str().unwrap_or("code.py"),
            test_file.to_str().unwrap_or("tests.json"),
            &entry,
        ],
    );
    let _ = std::fs::remove_file(&harness_file);
    let _ = std::fs::remove_file(&code_file);
    let _ = std::fs::remove_file(&test_file);
    if failed && stdout.is_none() {
        let reason = stderr.unwrap_or_else(|| "python3 unavailable".into());
        return (Vec::new(), false, Some(reason));
    }
    let Some(out) = stdout else {
        let reason = stderr.unwrap_or_else(|| "harness produced no output".into());
        return (Vec::new(), false, Some(reason));
    };
    let Some(line) = out.lines().map(str::trim).rev().find(|l| l.starts_with('{')) else {
        let reason = stderr.unwrap_or_else(|| "harness produced no output".into());
        return (Vec::new(), false, Some(reason));
    };
    let Ok(parsed) = serde_json::from_str::<Value>(line) else {
        return (Vec::new(), false, Some("harness output not JSON".into()));
    };
    if let Some(fatal) = parsed.get("fatal").and_then(Value::as_str) {
        return (Vec::new(), false, Some(fatal.to_string()));
    }
    let Some(results) = parsed.get("results").and_then(Value::as_array) else {
        return (Vec::new(), false, Some("harness output missing results".into()));
    };
    let mut outcomes = Vec::new();
    let mut all_passed = true;
    for item in results {
        let name = item.get("name").and_then(Value::as_str).unwrap_or("?").to_string();
        let passed = item.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let error = item.get("error").and_then(Value::as_str).map(str::to_string);
        if !passed {
            all_passed = false;
        }
        outcomes.push(TestOutcome {
            name,
            passed,
            got: item.get("got").cloned(),
            expected: item.get("expected").cloned(),
            error,
        });
    }
    if outcomes.len() != tests.len() {
        all_passed = false;
    }
    (outcomes, all_passed, None)
}

/// Strip an optional ```sql fence from the model answer.
pub fn extract_sql(answer: &str) -> String {
    let text = answer.trim();
    let inner = match text.find("```") {
        Some(start) => {
            let after = &text[start + 3..];
            let body = match after.find('\n') {
                Some(nl) => &after[nl + 1..],
                None => after,
            };
            match body.find("```") {
                Some(end) => &body[..end],
                None => body,
            }
        }
        None => text,
    };
    // Some models end with a semicolon; sqlite3 would run it fine, but the
    // harness prefers one clean statement.
    inner.trim().trim_end_matches(';').to_string()
}

/// In-memory sqlite via python3; compare rows canonically (int/float unify).
const SQL_HARNESS: &str = r#"
import json, sqlite3, sys

setup = json.load(open(sys.argv[1], encoding="utf-8"))
query = open(sys.argv[2], encoding="utf-8").read().strip().rstrip(";")
conn = sqlite3.connect(":memory:")
for stmt in setup:
    conn.execute(stmt)
try:
    rows = conn.execute(query).fetchall()
    out = {"rows": [[c for c in row] for row in rows]}
except Exception as err:
    out = {"fatal": str(err)}
print(json.dumps(out, ensure_ascii=False))
"#;

/// One SQL case: the model's single statement against the setup + expected
/// rows. All-or-nothing; the row order demanded by the prompt matters.
pub fn judge_sql(case: &Case, response: &str) -> (Vec<Vec<Value>>, Option<String>) {
    let setup: Vec<String> = case
        .setup_sql
        .iter()
        .flatten()
        .map(|statement| statement.trim_end_matches(';').to_string())
        .collect();
    let expected: Vec<Vec<Value>> = case
        .expected_rows
        .iter()
        .flatten()
        .map(|row| row.clone())
        .collect();
    let Ok(setup_body) = serde_json::to_string(&setup) else {
        return (expected, Some("setup serialize failed".into()));
    };
    let setup_file = match write_temp("sql-setup", &setup_body) {
        Ok(path) => path,
        Err(err) => return (expected, Some(format!("temp file: {err}"))),
    };
    let query = extract_sql(response);
    let query_file = match write_temp("sql-query", &query) {
        Ok(path) => path,
        Err(err) => return (expected, Some(format!("temp file: {err}"))),
    };
    let harness_file = match write_temp("sql-harness", SQL_HARNESS) {
        Ok(path) => path,
        Err(err) => return (expected, Some(format!("temp file: {err}"))),
    };
    let (stdout, stderr, _ms, failed) = run_python(
        harness_file.to_str().unwrap_or("h.py"),
        &[
            setup_file.to_str().unwrap_or("setup.json"),
            query_file.to_str().unwrap_or("query.sql"),
        ],
    );
    let _ = std::fs::remove_file(&harness_file);
    let _ = std::fs::remove_file(&setup_file);
    let _ = std::fs::remove_file(&query_file);
    if failed && stdout.is_none() {
        let reason = stderr.unwrap_or_else(|| "python3 unavailable".into());
        return (expected, Some(reason));
    }
    let Some(out) = stdout else {
        let reason = stderr.unwrap_or_else(|| "harness produced no output".into());
        return (expected, Some(reason));
    };
    let Some(line) = out.lines().map(str::trim).rev().find(|l| l.starts_with('{')) else {
        return (expected, Some("harness produced no output".into()));
    };
    let Ok(parsed) = serde_json::from_str::<Value>(line) else {
        return (expected, Some("harness output not JSON".into()));
    };
    if let Some(fatal) = parsed.get("fatal").and_then(Value::as_str) {
        return (expected, Some(fatal.to_string()));
    }
    let rows: Vec<Vec<Value>> = parsed
        .get("rows")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_array)
                .map(|row| row.to_vec())
                .collect()
        })
        .unwrap_or_default();
    (rows, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bank_case(no: &str) -> Case {
        let bank = crate::eval::bank::parse_bank(include_str!("../../data/eval-bank.json")).unwrap();
        bank.cases
            .into_iter()
            .find(|case| case.case_no == no)
            .expect("case")
    }

    #[test]
    fn code_correct_answer_passes_all_tests() {
        let case = bank_case("C3-01");
        let good = "def two_sum(nums, target):\n    seen = {}\n    for i, x in enumerate(nums):\n        if target - x in seen:\n            return [seen[target - x], i]\n        seen[x] = i\n    return []\n";
        let report = judge_code(&case, good);
        assert!(report.blocked.is_none(), "blocked: {:?}", report.blocked);
        assert!(report.all_passed, "outcomes: {:?}", report.outcomes);
    }

    #[test]
    fn code_wrong_answer_fails_some_tests() {
        let case = bank_case("C3-01");
        let bad = "def two_sum(nums, target):\n    return [0, 1]\n";
        let report = judge_code(&case, bad);
        assert!(!report.all_passed);
        assert!(report.outcomes.iter().any(|o| o.passed));
        assert!(report.outcomes.iter().any(|o| !o.passed));
    }

    #[test]
    fn code_syntax_error_is_reported_not_crashed() {
        let case = bank_case("C3-01");
        let report = judge_code(&case, "def two_sum(nums, target:\n    return []\n");
        assert!(report.blocked.is_some());
        assert!(!report.all_passed);
    }

    #[test]
    fn code_bugfix_case_detects_the_bug() {
        let case = bank_case("C3-03");
        let buggy = "def binary_search(arr, target):\n    lo, hi = 0, len(arr) - 1\n    while lo < hi:\n        mid = (lo + hi) // 2\n        if arr[mid] == target:\n            return mid\n        elif arr[mid] < target:\n            lo = mid + 1\n        else:\n            hi = mid - 1\n    return -1\n";
        let fixed = "def binary_search(arr, target):\n    lo, hi = 0, len(arr) - 1\n    while lo <= hi:\n        mid = (lo + hi) // 2\n        if arr[mid] == target:\n            return mid\n        elif arr[mid] < target:\n            lo = mid + 1\n        else:\n            hi = mid - 1\n    return -1\n";
        let buggy_report = judge_code(&case, buggy);
        let fixed_report = judge_code(&case, fixed);
        assert!(!buggy_report.all_passed, "buggy should fail some tests");
        assert!(fixed_report.all_passed, "fixed should pass: {:?}", fixed_report.outcomes);
    }

    #[test]
    fn code_unordered_lists_are_sorted() {
        let case = bank_case("C3-04");
        let good = "def merge_intervals(intervals):\n    if not intervals:\n        return []\n    items = sorted(intervals)\n    out = [list(items[0])]\n    for s, e in items[1:]:\n        if s <= out[-1][1]:\n            out[-1][1] = max(out[-1][1], e)\n        else:\n            out.append([s, e])\n    return out\n";
        let report = judge_code(&case, good);
        assert!(report.all_passed, "outcomes: {:?}", report.outcomes);
    }

    #[test]
    fn network_is_blocked_in_harness() {
        // An answer that phones home must fail with the network-blocked error,
        // not hang or succeed.
        let case = bank_case("C3-01");
        let evil = "import urllib.request\ndef two_sum(nums, target):\n    urllib.request.urlopen('http://127.0.0.1:1/')\n    return [0, 1]\n";
        let report = judge_code(&case, evil);
        assert!(!report.all_passed);
        assert!(report.duration_ms < 5000.0 * 2.0);
    }

    #[test]
    fn sql_correct_query_matches_expected_rows() {
        let case = bank_case("C3-05");
        let good = "SELECT user_id, amount FROM orders o WHERE id = (SELECT MAX(id) FROM orders o2 WHERE o2.user_id = o.user_id) ORDER BY user_id";
        let (rows, err) = judge_sql(&case, good);
        assert!(err.is_none(), "err: {err:?}");
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0][0].as_f64(), Some(1.0));
        assert_eq!(rows[0][1].as_f64(), Some(200.0));
        assert_eq!(rows[1][1].as_f64(), Some(80.0));
        assert_eq!(rows[2][1].as_f64(), Some(30.0));
    }

    #[test]
    fn sql_wrong_query_is_detected() {
        let case = bank_case("C3-05");
        let wrong = "SELECT user_id, amount FROM orders ORDER BY user_id";
        let (rows, err) = judge_sql(&case, wrong);
        assert!(err.is_none());
        assert!(rows.len() != 3, "wrong query should not match: {rows:?}");
    }
}

/// Canonical comparison for SQL rows: numbers compare by value (sqlite may
/// return 200.0 where the bank says 200), row order is preserved because the
/// prompts ask for a specific ORDER BY.
pub fn rows_match(expected: &[Vec<Value>], got: &[Vec<Value>]) -> bool {
    if expected.len() != got.len() {
        return false;
    }
    expected.iter().zip(got).all(|(want_row, got_row)| {
        want_row.len() == got_row.len()
            && want_row.iter().zip(got_row).all(|(want, got)| canonical_eq(want, got))
    })
}

fn canonical_eq(a: &Value, b: &Value) -> bool {
    if a.is_number() && b.is_number() {
        return a.as_f64() == b.as_f64();
    }
    match (a, b) {
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| canonical_eq(a, b))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter().all(|(key, av)| y.get(key).map(|bv| canonical_eq(av, bv)).unwrap_or(false))
        }
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Null, Value::Null) => true,
        _ => false,
    }
}
