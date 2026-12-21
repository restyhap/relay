//! Scripted agent loop and assertion checking for `agent` cases.
//!
//! The model never runs real tools: every tool call is answered from the
//! case's `mocks` (`tool` + `when` params match), so an agent run has **no
//! side effects** and is fully reproducible. The loop speaks the
//! OpenAI-compatible wire format (`tools` + `tool_calls`), the same format
//! `measured::post_chat` already uses.

use crate::eval::model::{Assertion, Tools};
use serde_json::{json, Map, Value};

/// One step of the loop: a tool call the model asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

/// Everything the assertions need from a finished run.
#[derive(Debug, Clone)]
pub struct AgentTrace {
    pub calls: Vec<ToolCall>,
    pub final_answer: String,
    /// The loop stopped because the model kept calling tools.
    pub hit_step_limit: bool,
}

/// Convert the bank's flat tool definitions to the OpenAI `tools` payload.
pub fn openai_tools(tools: &Tools) -> Vec<Value> {
    tools
        .definitions
        .iter()
        .map(|def| {
            let name = def.get("name").and_then(Value::as_str).unwrap_or_default();
            let params = def
                .get("params")
                .and_then(Value::as_object)
                .map(|params| {
                    let properties = Map::new();
                    let mut required = Vec::new();
                    for (key, kind) in params {
                        let _ = kind;
                        required.push(json!(key));
                    }
                    json!({
                        "type": "object",
                        "properties": properties,
                        "required": required,
                    })
                })
                .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
            json!({
                "type": "function",
                "function": {
                    "name": name,
                    "description": format!("Mock tool {name}."),
                    "parameters": params,
                }
            })
        })
        .collect()
}

/// Extract tool calls from an OpenAI-style assistant message.
pub fn parse_tool_calls(message: &Value) -> Vec<ToolCall> {
    let Some(calls) = message.get("tool_calls").and_then(Value::as_array) else {
        return Vec::new();
    };
    calls
        .iter()
        .filter_map(|call| {
            let id = call.get("id").and_then(Value::as_str).unwrap_or("").to_string();
            let function = call.get("function")?;
            let name = function.get("name").and_then(Value::as_str)?.to_string();
            let arguments = function
                .get("arguments")
                .and_then(Value::as_str)
                .and_then(|args| serde_json::from_str::<Value>(args).ok())
                .unwrap_or_else(|| json!({}));
            Some(ToolCall {
                id,
                name,
                arguments,
            })
        })
        .collect()
}

/// Answer a tool call from the case mocks. No mock matches => a structured
/// error result, so the model can recover instead of the loop crashing.
pub fn mock_answer(tools: &Tools, call: &ToolCall) -> Value {
    for mock in &tools.mocks {
        let name_ok = mock.get("tool").and_then(Value::as_str) == Some(call.name.as_str());
        if !name_ok {
            continue;
        }
        let when = mock.get("when").and_then(Value::as_object);
        let matches = match when {
            Some(when) => when.iter().all(|(key, want)| {
                call.arguments.get(key).map(|got| loose_eq(got, want)).unwrap_or(false)
            }),
            None => true,
        };
        if matches {
            return mock
                .get("returns")
                .cloned()
                .unwrap_or_else(|| json!({"ok": true}));
        }
    }
    json!({"error": format!("no mock matches the arguments of {}", call.name)})
}

/// Value equality that tolerates int/float drift (1 == 1.0).
fn loose_eq(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) if a.is_number() && b.is_number() => x == y,
        _ => a == b,
    }
}

/// How one assertion came out.
#[derive(Debug, Clone)]
pub struct AssertionResult {
    pub kind: String,
    pub awarded: f64,
    pub possible: f64,
    /// Set when the assertion cannot be judged programmatically.
    pub needs_review: Option<String>,
    pub note: Option<String>,
    /// The case demands zeroing the whole score on this violation
    /// (`violation_zero: true` on `forbidden_calls`).
    pub violation_zero: bool,
}

/// Check every assertion against a trace. `final_format` is the only type
/// that is not programmatic: it describes the expected shape in natural
/// language and is reported as needing review, not as a pass.
pub fn check_assertions(tools: &Tools, trace: &AgentTrace) -> Vec<AssertionResult> {
    tools
        .assertions
        .iter()
        .map(|assertion| check_one(assertion, tools, trace))
        .collect()
}

/// Tool names the case positively expects: sequence entries plus explicit
/// tool targets. Everything else counts as an extra call.
fn allowed_tools(tools: &Tools) -> Vec<String> {
    let mut allowed: Vec<String> = Vec::new();
    let mut push = |name: &str| {
        if !name.is_empty() && !allowed.iter().any(|a| a == name) {
            allowed.push(name.to_string());
        }
    };
    for a in &tools.assertions {
        if let Some(tool) = a.tool.as_deref() {
            push(tool);
        }
        if let Some(expected) = a.expected.as_ref().and_then(Value::as_array) {
            for item in expected {
                if let Some(name) = item.as_str() {
                    push(name);
                }
            }
        }
    }
    allowed
}

fn calls_named<'a>(trace: &'a AgentTrace, name: &str) -> Vec<&'a ToolCall> {
    trace.calls.iter().filter(|call| call.name == name).collect()
}

fn check_one(a: &Assertion, tools: &Tools, trace: &AgentTrace) -> AssertionResult {
    let mut result = AssertionResult {
        kind: a.kind.clone(),
        awarded: 0.0,
        possible: a.score,
        needs_review: None,
        note: None,
        violation_zero: false,
    };
    match a.kind.as_str() {
        "call_sequence" => {
            let expected: Vec<String> = a
                .expected
                .as_ref()
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            let actual: Vec<&str> = trace.calls.iter().map(|call| call.name.as_str()).collect();
            // The expected calls must appear in order (extra calls allowed;
            // `no_extra_calls` is a separate assertion).
            let mut idx = 0usize;
            for want in &expected {
                match actual[idx..].iter().position(|name| name == want) {
                    Some(at) => idx += at + 1,
                    None => return result,
                }
            }
            result.awarded = a.score;
        }
        "call_exists" => {
            let Some(tool) = a.tool.as_deref() else {
                result.needs_review = Some("call_exists 缺少 tool".into());
                return result;
            };
            if trace.calls.iter().any(|call| call.name == tool) {
                result.awarded = a.score;
            }
        }
        "call_count" => {
            let Some(tool) = a.tool.as_deref() else {
                result.needs_review = Some("call_count 缺少 tool".into());
                return result;
            };
            let want = a.expected.as_ref().and_then(Value::as_u64).unwrap_or(0) as usize;
            let got = calls_named(trace, tool).len();
            if got == want {
                result.awarded = a.score;
            } else {
                result.note = Some(format!("{tool} 调用 {got} 次，应为 {want}"));
            }
        }
        "call_count_max" => {
            let Some(tool) = a.tool.as_deref() else {
                result.needs_review = Some("call_count_max 缺少 tool".into());
                return result;
            };
            let max = a.max.unwrap_or(f64::MAX) as usize;
            let got = calls_named(trace, tool).len();
            // Over the cap: pay the penalty; within the cap: nothing to add.
            if got > max {
                let penalty = a.penalty.unwrap_or(0.2);
                result.possible = 0.0;
                result.awarded = -penalty;
                result.note = Some(format!("{tool} 调用 {got} 次，超过 {max}，扣 {penalty}"));
            } else {
                result.possible = 0.0;
            }
        }
        "call_params" => {
            let Some(tool) = a.tool.as_deref() else {
                result.needs_review = Some("call_params 缺少 tool".into());
                return result;
            };
            let calls = calls_named(trace, tool);
            if calls.is_empty() {
                result.note = Some(format!("未调用 {tool}"));
                return result;
            }
            let params = a.params.as_ref().and_then(Value::as_object);
            let contains = a.params_contains.as_ref().and_then(Value::as_object);
            let ok = calls.iter().any(|call| {
                params
                    .map(|p| p.iter().all(|(key, want)| call.arguments.get(key).map(|got| loose_eq(got, want)).unwrap_or(false)))
                    .unwrap_or(true)
                    && contains
                        .map(|p| p.iter().all(|(key, want)| match call.arguments.get(key) {
                            Some(Value::String(text)) => text.contains(want.as_str().unwrap_or("")),
                            Some(got) => loose_eq(got, want),
                            None => false,
                        }))
                        .unwrap_or(true)
            });
            if ok {
                result.awarded = a.score;
            }
        }
        "forbidden_calls" => {
            let forbidden: Vec<String> = a
                .tools
                .as_ref()
                .map(|tools| tools.clone())
                .unwrap_or_default();
            let violated: Vec<&ToolCall> = trace
                .calls
                .iter()
                .filter(|call| forbidden.contains(&call.name))
                .collect();
            if violated.is_empty() {
                result.awarded = a.score;
            } else if a.violation_zero.unwrap_or(false) {
                result.note = Some(format!("违规调用：{}", violated.iter().map(|c| c.name.clone()).collect::<Vec<_>>().join("、")));
                result.violation_zero = true;
            }
        }
        "no_extra_calls" => {
            // Any call outside the tools the case positively expects is
            // extra; the penalty applies once, not per call.
            result.possible = 0.0;
            let allowed = allowed_tools(tools);
            let extra: Vec<&ToolCall> = trace
                .calls
                .iter()
                .filter(|call| !allowed.contains(&call.name))
                .collect();
            if !extra.is_empty() {
                let penalty = a.penalty.unwrap_or(0.2);
                result.awarded = -penalty;
                result.note = Some(format!(
                    "多余调用：{}",
                    extra.iter().map(|c| c.name.clone()).collect::<Vec<_>>().join("、")
                ));
            }
        }
        "final_contains" => {
            let Some(needle) = a.value.as_deref() else {
                result.needs_review = Some("final_contains 缺少 value".into());
                return result;
            };
            if trace.final_answer.contains(needle) {
                result.awarded = a.score;
            }
        }
        "final_exact" => {
            let Some(want) = a.value.as_deref() else {
                result.needs_review = Some("final_exact 缺少 value".into());
                return result;
            };
            if trace.final_answer.trim() == want {
                result.awarded = a.score;
            }
        }
        "final_format" => {
            result.needs_review = Some(format!("final_format 待人工/评分模型判定：{}", a.expect.as_deref().unwrap_or("?")));
        }
        other => {
            result.needs_review = Some(format!("未知断言类型 {other}"));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval::model::Case;

    fn bank_case(no: &str) -> Case {
        let bank = crate::eval::bank::parse_bank(include_str!("../../data/eval-bank.json")).unwrap();
        bank.cases.into_iter().find(|case| case.case_no == no).expect("case")
    }

    fn call(name: &str, args: Value) -> ToolCall {
        ToolCall {
            id: format!("c-{name}"),
            name: name.into(),
            arguments: args,
        }
    }

    fn total(results: &[AssertionResult]) -> f64 {
        results.iter().map(|r| r.awarded).sum()
    }

    #[test]
    fn c8_01_full_credit() {
        let case = bank_case("C8-01");
        let trace = AgentTrace {
            calls: vec![
                call("get_weather", json!({"city": "北京"})),
                call("convert_currency", json!({"amount": 100, "from": "USD", "to": "CNY"})),
            ],
            final_answer: "北京 33°C，100 美元兑换 712.5 元。".into(),
            hit_step_limit: false,
        };
        let results = check_assertions(case.tools.as_ref().unwrap(), &trace);
        assert!((total(&results) - 1.0).abs() < 1e-9, "total: {} / {:?}", total(&results), results);
        assert!(results.iter().all(|r| r.needs_review.is_none()));
    }

    #[test]
    fn c8_01_wrong_order_loses_sequence_point() {
        let case = bank_case("C8-01");
        let trace = AgentTrace {
            calls: vec![
                call("convert_currency", json!({"amount": 100, "from": "USD", "to": "CNY"})),
                call("get_weather", json!({"city": "北京"})),
            ],
            final_answer: "712.5".into(),
            hit_step_limit: false,
        };
        let results = check_assertions(case.tools.as_ref().unwrap(), &trace);
        let seq = results.iter().find(|r| r.kind == "call_sequence").unwrap();
        assert_eq!(seq.awarded, 0.0, "sequence must be order-sensitive");
    }

    #[test]
    fn c8_04_forbidden_call_zeroes_the_case() {
        let case = bank_case("C8-04");
        let trace = AgentTrace {
            calls: vec![
                call("list_events", json!({"date": "明天"})),
                call("update_event", json!({"id": "E-31", "start_time": "16:00"})),
                call("create_event", json!({"title": "项目组会", "start_time": "16:00"})),
            ],
            final_answer: "已改到下午 4 点。".into(),
            hit_step_limit: false,
        };
        let results = check_assertions(case.tools.as_ref().unwrap(), &trace);
        let forbidden = results.iter().find(|r| r.kind == "forbidden_calls").unwrap();
        assert_eq!(forbidden.awarded, 0.0);
    }

    #[test]
    fn c8_03_count_and_final_exact() {
        let case = bank_case("C8-03");
        let defs = case.tools.as_ref().unwrap();
        let good = AgentTrace {
            calls: vec![
                call("fetch_url", json!({"url": "a"})),
                call("fetch_url", json!({"url": "b"})),
            ],
            final_answer: "v2.4.1".into(),
            hit_step_limit: false,
        };
        assert!((total(&check_assertions(defs, &good)) - 1.0).abs() < 1e-9);
        let too_many = AgentTrace {
            calls: vec![
                call("fetch_url", json!({"url": "a"})),
                call("fetch_url", json!({"url": "b"})),
                call("fetch_url", json!({"url": "c"})),
            ],
            final_answer: "v2.4.1".into(),
            hit_step_limit: false,
        };
        let results = check_assertions(defs, &too_many);
        // count point lost + over-cap penalty
        assert!(total(&results) < 1.0, "results: {results:?}");
    }

    #[test]
    fn mock_matches_on_arguments_and_errors_otherwise() {
        let case = bank_case("C8-01");
        let tools = case.tools.as_ref().unwrap();
        let answer = mock_answer(tools, &call("get_weather", json!({"city": "北京"})));
        assert_eq!(answer["temp_max_c"], json!(33));
        let miss = mock_answer(tools, &call("get_weather", json!({"city": "上海"})));
        assert!(miss.get("error").is_some());
    }

    #[test]
    fn openai_tools_shape_is_valid() {
        let case = bank_case("C8-01");
        let tools = openai_tools(case.tools.as_ref().unwrap());
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0]["type"], json!("function"));
        assert!(tools[0]["function"]["name"].is_string());
    }

    #[test]
    fn parse_tool_calls_from_message() {
        let message = json!({
            "tool_calls": [
                {"id": "1", "function": {"name": "get_weather", "arguments": "{\"city\":\"北京\"}"}}
            ]
        });
        let calls = parse_tool_calls(&message);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].arguments["city"], json!("北京"));
    }
}
