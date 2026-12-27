//! Outbound HTTP identity shared by probes, measurement and the gateway.
//!
//! OpenCode Go / Console hosted endpoints reject requests that do not carry a
//! stable `x-opencode-session` header (HTTP 400 `MissingSessionID`), so Relay
//! stamps its own session id on direct calls and forwards the incoming one
//! when proxying OpenCode traffic.

use serde_json::{json, Value};
use std::sync::OnceLock;

/// Relay's own user agent — OpenCode asks clients to identify themselves
/// instead of using a generic SDK/HTTP-library name.
pub fn user_agent() -> &'static str {
    concat!("relay/", env!("CARGO_PKG_VERSION"))
}

/// Whether a URL points at Nous Portal's OpenAI-compatible inference API.
pub fn is_nous_portal_endpoint(url: &str) -> bool {
    url.to_ascii_lowercase()
        .contains("inference-api.nousresearch.com")
}

/// Nous Portal rejects raw API-key `/chat/completions` calls with HTTP 400
/// `missing tags` unless the JSON body carries top-level `tags` with a
/// `user=` entry. Preserve caller-supplied tags and only add what is missing.
pub fn apply_nous_request_tags(url: &str, body: &mut Value) {
    if !is_nous_portal_endpoint(url) || !url.trim_end_matches('/').ends_with("/chat/completions") {
        return;
    }
    let Some(object) = body.as_object_mut() else {
        return;
    };
    let has_user_tag = object
        .get("tags")
        .and_then(Value::as_array)
        .is_some_and(|tags| {
            tags.iter()
                .filter_map(Value::as_str)
                .any(|tag| tag.starts_with("user="))
        });
    if has_user_tag {
        return;
    }
    match object.get_mut("tags") {
        Some(Value::Array(tags)) => tags.push(Value::String("user=relay".into())),
        _ => {
            object.insert("tags".into(), json!(["user=relay"]));
        }
    }
}

/// Stable session id for this process (routing + prompt-cache hint).
pub fn session_id() -> &'static str {
    static SESSION: OnceLock<String> = OnceLock::new();
    SESSION.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        format!("relay-{:x}-{:x}", std::process::id(), nanos)
    })
}

/// Whether a base URL points at OpenCode's hosted inference endpoints.
pub fn is_opencode_endpoint(url: &str) -> bool {
    url.contains("opencode.ai")
}

/// Attach the session header: forward the caller's session when present,
/// otherwise generate one for OpenCode hosted endpoints.
pub fn with_session(
    request: reqwest::RequestBuilder,
    url: &str,
    incoming: Option<&str>,
) -> reqwest::RequestBuilder {
    match incoming.filter(|value| !value.is_empty()) {
        Some(session) => request.header("x-opencode-session", session),
        None if is_opencode_endpoint(url) => request.header("x-opencode-session", session_id()),
        None => request,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        apply_nous_request_tags, is_opencode_endpoint, session_id, user_agent,
    };
    use serde_json::json;

    #[test]
    fn detects_opencode_hosts() {
        assert!(is_opencode_endpoint("https://opencode.ai/inference/go"));
        assert!(is_opencode_endpoint("https://api.opencode.ai/v2"));
        assert!(!is_opencode_endpoint("https://api.openai.com/v1"));
    }

    #[test]
    fn adds_nous_user_tag_only_to_chat_bodies() {
        let mut body = json!({"model": "upstage/solar-mini-4-5:free", "messages": []});
        apply_nous_request_tags(
            "https://inference-api.nousresearch.com/v1/chat/completions",
            &mut body,
        );
        assert_eq!(body["tags"], json!(["user=relay"]));

        let mut existing = json!({"tags": ["product=relay", "client=relay/0.2.5"]});
        apply_nous_request_tags(
            "https://inference-api.nousresearch.com/v1/chat/completions",
            &mut existing,
        );
        assert_eq!(
            existing["tags"],
            json!(["product=relay", "client=relay/0.2.5", "user=relay"])
        );

        let mut already_tagged = json!({"tags": ["user=someone"]});
        apply_nous_request_tags(
            "https://inference-api.nousresearch.com/v1/chat/completions",
            &mut already_tagged,
        );
        assert_eq!(already_tagged["tags"], json!(["user=someone"]));

        let mut other_provider = json!({"messages": []});
        apply_nous_request_tags("https://api.openai.com/v1/chat/completions", &mut other_provider);
        assert!(other_provider.get("tags").is_none());

        let mut image_body = json!({"prompt": "square"});
        apply_nous_request_tags(
            "https://inference-api.nousresearch.com/v1/images/generations",
            &mut image_body,
        );
        assert!(image_body.get("tags").is_none());
    }

    #[test]
    fn session_id_is_stable_and_non_empty() {
        assert!(!session_id().is_empty());
        assert_eq!(session_id(), session_id());
        assert!(user_agent().starts_with("relay/"));
    }
}
