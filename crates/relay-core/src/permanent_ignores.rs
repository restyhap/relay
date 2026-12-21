//! Permanent "never show this again" decisions from the diagnostics page.
//!
//! Two kinds of permanent ignores are stored here:
//!
//! - **Config warnings** — one entry per `(file path, warning code, subject)`.
//!   The warning stays in the scan result so the UI can list it behind a
//!   "show ignored" toggle, but it no longer shows up by default and no longer
//!   counts toward the navigation badge.
//! - **Quick-fix issues** — one entry per `(provider, issue kind)`. Unlike the
//!   per-model dismiss in `request_diag`, this also silences *future* failures
//!   of the same kind for that provider (e.g. "this provider always rate
//!   limits, stop telling me").
//!
//! Everything lives in the Relay data dir, so decisions survive restarts and
//! config rescans.

use crate::store::{data_dir, now_millis, read_json, write_bytes};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

/// Identity of one config warning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WarningKey {
    pub path: String,
    pub code: String,
    #[serde(default)]
    pub subject: Option<String>,
}

/// Identity of one quick-fix issue group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueKey {
    pub provider: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WarningIgnore {
    pub path: String,
    pub code: String,
    #[serde(default)]
    pub subject: Option<String>,
    pub ignored_at: u64,
}

impl WarningIgnore {
    fn matches(&self, key: &WarningKey) -> bool {
        self.path == key.path && self.code == key.code && self.subject == key.subject
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueIgnore {
    pub provider: String,
    pub kind: String,
    pub ignored_at: u64,
}

impl IssueIgnore {
    fn matches(&self, key: &IssueKey) -> bool {
        self.provider == key.provider && self.kind == key.kind
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermanentIgnores {
    #[serde(default)]
    pub warnings: Vec<WarningIgnore>,
    #[serde(default)]
    pub issues: Vec<IssueIgnore>,
}

fn path() -> PathBuf {
    data_dir().join("permanent-ignores.json")
}

fn state() -> &'static Mutex<PermanentIgnores> {
    static STATE: OnceLock<Mutex<PermanentIgnores>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(read_json(&path()).unwrap_or_default()))
}

fn persist(state: &PermanentIgnores) {
    if let Ok(bytes) = serde_json::to_vec_pretty(state) {
        let _ = write_bytes(&path(), &bytes);
    }
}

fn sort_warnings(ignores: &mut Vec<WarningIgnore>) {
    ignores.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then(a.code.cmp(&b.code))
            .then(a.subject.cmp(&b.subject))
    });
    ignores.dedup_by(|a, b| {
        a.matches(&WarningKey {
            path: b.path.clone(),
            code: b.code.clone(),
            subject: b.subject.clone(),
        })
    });
}

fn sort_issues(ignores: &mut Vec<IssueIgnore>) {
    ignores.sort_by(|a, b| a.provider.cmp(&b.provider).then(a.kind.cmp(&b.kind)));
    ignores.dedup_by(|a, b| {
        a.matches(&IssueKey {
            provider: b.provider.clone(),
            kind: b.kind.clone(),
        })
    });
}

/// Current permanent decisions.
pub fn snapshot() -> PermanentIgnores {
    state()
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_default()
}

/// Permanently hide the given config warnings. Calling it twice is a no-op.
pub fn ignore_warnings(keys: &[WarningKey]) -> PermanentIgnores {
    let Ok(mut state) = state().lock() else {
        return PermanentIgnores::default();
    };
    let now = now_millis();
    for key in keys {
        if state.warnings.iter().any(|entry| entry.matches(key)) {
            continue;
        }
        state.warnings.push(WarningIgnore {
            path: key.path.clone(),
            code: key.code.clone(),
            subject: key.subject.clone(),
            ignored_at: now,
        });
    }
    sort_warnings(&mut state.warnings);
    persist(&state);
    state.clone()
}

/// Bring permanently ignored config warnings back.
pub fn restore_warnings(keys: &[WarningKey]) -> PermanentIgnores {
    let Ok(mut state) = state().lock() else {
        return PermanentIgnores::default();
    };
    state
        .warnings
        .retain(|entry| !keys.iter().any(|key| entry.matches(key)));
    persist(&state);
    state.clone()
}

/// Permanently hide a provider + issue kind from quick fixes and totals.
pub fn ignore_issues(keys: &[IssueKey]) -> PermanentIgnores {
    let Ok(mut state) = state().lock() else {
        return PermanentIgnores::default();
    };
    let now = now_millis();
    for key in keys {
        if state.issues.iter().any(|entry| entry.matches(key)) {
            continue;
        }
        state.issues.push(IssueIgnore {
            provider: key.provider.clone(),
            kind: key.kind.clone(),
            ignored_at: now,
        });
    }
    sort_issues(&mut state.issues);
    persist(&state);
    state.clone()
}

/// Bring permanently ignored provider issues back.
pub fn restore_issues(keys: &[IssueKey]) -> PermanentIgnores {
    let Ok(mut state) = state().lock() else {
        return PermanentIgnores::default();
    };
    state
        .issues
        .retain(|entry| !keys.iter().any(|key| entry.matches(key)));
    persist(&state);
    state.clone()
}

/// True when `(provider, kind)` is permanently ignored.
pub fn is_issue_ignored(provider: &str, kind: &str) -> bool {
    state()
        .lock()
        .map(|state| {
            state
                .issues
                .iter()
                .any(|entry| entry.provider == provider && entry.kind == kind)
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: &str, subject: Option<&str>) -> WarningKey {
        WarningKey {
            path: "/tmp/opencode.jsonc".into(),
            code: code.into(),
            subject: subject.map(str::to_string),
        }
    }

    #[test]
    fn warning_identity_includes_subject() {
        let entry = WarningIgnore {
            path: "/tmp/opencode.jsonc".into(),
            code: "plaintext-key".into(),
            subject: Some("openai".into()),
            ignored_at: 1,
        };
        assert!(entry.matches(&key("plaintext-key", Some("openai"))));
        assert!(!entry.matches(&key("plaintext-key", Some("anthropic"))));
        assert!(!entry.matches(&key("plaintext-key", None)));
        assert!(!entry.matches(&key("other", Some("openai"))));
    }

    #[test]
    fn issue_identity_is_provider_and_kind() {
        let entry = IssueIgnore {
            provider: "opencode-go".into(),
            kind: "limited".into(),
            ignored_at: 1,
        };
        assert!(entry.matches(&IssueKey {
            provider: "opencode-go".into(),
            kind: "limited".into()
        }));
        assert!(!entry.matches(&IssueKey {
            provider: "opencode-go".into(),
            kind: "key".into()
        }));
        assert!(!entry.matches(&IssueKey {
            provider: "amd".into(),
            kind: "limited".into()
        }));
    }
}
