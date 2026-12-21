//! Outbound HTTP identity shared by probes, measurement and the gateway.
//!
//! OpenCode Go / Console hosted endpoints reject requests that do not carry a
//! stable `x-opencode-session` header (HTTP 400 `MissingSessionID`), so Relay
//! stamps its own session id on direct calls and forwards the incoming one
//! when proxying OpenCode traffic.

use std::sync::OnceLock;

/// Relay's own user agent — OpenCode asks clients to identify themselves
/// instead of using a generic SDK/HTTP-library name.
pub fn user_agent() -> &'static str {
    concat!("relay/", env!("CARGO_PKG_VERSION"))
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
    use super::{is_opencode_endpoint, session_id, user_agent};

    #[test]
    fn detects_opencode_hosts() {
        assert!(is_opencode_endpoint("https://opencode.ai/inference/go"));
        assert!(is_opencode_endpoint("https://api.opencode.ai/v2"));
        assert!(!is_opencode_endpoint("https://api.openai.com/v1"));
    }

    #[test]
    fn session_id_is_stable_and_non_empty() {
        assert!(!session_id().is_empty());
        assert_eq!(session_id(), session_id());
        assert!(user_agent().starts_with("relay/"));
    }
}
