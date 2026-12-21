use crate::scan::resolve_tilde;
use crate::store::write_bytes;
use regex::Regex;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;

const SCHEMA_URL: &str = "https://opencode.ai/config.json";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpencodeInfo {
    pub path: String,
    pub version: Option<String>,
}

/// Extra bin directories used by common Node version managers / package
/// managers. GUI-launched apps do not inherit the terminal PATH, so `opencode`
/// installed via fnm/nvm/homebrew often exists but is invisible.
fn node_manager_bins() -> Vec<String> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let mut bins = Vec::new();
    let mut push_node_versions = |base: PathBuf| {
        let Ok(entries) = std::fs::read_dir(&base) else {
            return;
        };
        let mut versions: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .collect();
        // Newest first so the freshest install wins.
        versions.sort();
        versions.reverse();
        for version in versions {
            let bin = version.join("installation").join("bin").join("opencode");
            if bin.is_file() {
                bins.push(bin.to_string_lossy().to_string());
            }
            let bin = version.join("bin").join("opencode");
            if bin.is_file() {
                bins.push(bin.to_string_lossy().to_string());
            }
        }
    };
    push_node_versions(home.join(".local/share/fnm/node-versions"));
    push_node_versions(home.join("Library/Application Support/fnm/node-versions"));
    push_node_versions(home.join(".fnm/node-versions"));
    push_node_versions(home.join(".nvm/versions/node"));

    for dir in [
        ".local/bin",
        ".bun/bin",
        ".volta/bin",
        ".asdf/shims",
        "Library/pnpm",
        ".local/share/pnpm",
        ".npm-global/bin",
    ] {
        let bin = home.join(dir).join("opencode");
        if bin.is_file() {
            bins.push(bin.to_string_lossy().to_string());
        }
    }
    bins
}

/// Ask the user's login shell where `opencode` is. This mirrors what a
/// terminal session sees (fnm/nvm/asdf init scripts live in .zshrc).
fn login_shell_opencode() -> Option<String> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    for flag in ["-ilc", "-lc"] {
        let Ok(output) = Command::new(&shell)
            .args([flag, "command -v opencode"])
            .output()
        else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        for line in text.lines().rev() {
            let candidate = line.trim();
            if candidate.starts_with('/') && Path::new(candidate).is_file() {
                return Some(candidate.to_string());
            }
        }
    }
    None
}

fn candidates() -> Vec<String> {
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(value) = std::env::var("OPENCODE_BIN") {
        if !value.trim().is_empty() {
            candidates.push(value);
        }
    }
    candidates.push("opencode".into());
    if let Some(home) = dirs::home_dir() {
        candidates.push(
            home.join(".opencode")
                .join("bin")
                .join(if cfg!(windows) {
                    "opencode.exe"
                } else {
                    "opencode"
                })
                .to_string_lossy()
                .to_string(),
        );
    }
    candidates.push("/opt/homebrew/bin/opencode".into());
    candidates.push("/usr/local/bin/opencode".into());
    candidates.extend(node_manager_bins());
    if let Some(shell_path) = login_shell_opencode() {
        if !candidates.contains(&shell_path) {
            candidates.push(shell_path);
        }
    }
    candidates
}

/// Locate the installed OpenCode CLI (best effort).
pub fn locate_opencode() -> Option<String> {
    for candidate in candidates() {
        let Ok(output) = Command::new(&candidate).arg("--version").output() else {
            continue;
        };
        if output.status.success() {
            return Some(candidate);
        }
    }
    None
}

/// Path + version of the installed OpenCode CLI.
pub fn opencode_info() -> Option<OpencodeInfo> {
    for candidate in candidates() {
        for flag in ["--version", "-v"] {
            let Ok(output) = Command::new(&candidate).arg(flag).output() else {
                continue;
            };
            if !output.status.success() {
                continue;
            }
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return Some(OpencodeInfo {
                path: candidate,
                version: extract_version(&text),
            });
        }
    }
    None
}

/// Models currently exposed by `opencode models`, as `provider/model` refs.
pub fn list_opencode_models() -> Vec<String> {
    let Some(bin) = locate_opencode() else {
        return Vec::new();
    };
    let Ok(output) = Command::new(bin).arg("models").output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| line.contains('/') && !line.contains(' '))
        .map(str::to_string)
        .collect()
}

/// Detect the installed OpenCode version (best effort).
pub fn detect_opencode_version() -> Option<String> {
    opencode_info().and_then(|info| info.version)
}

fn extract_version(text: &str) -> Option<String> {
    let regex = Regex::new(r"v?(\d+)\.(\d+)\.(\d+)").ok()?;
    regex
        .captures(text)
        .map(|captures| format!("{}.{}.{}", &captures[1], &captures[2], &captures[3]))
}

fn major(version: Option<&str>) -> Option<u64> {
    version?.split('.').next()?.parse().ok()
}

/// The schema flavor detected from the installed version.
pub fn schema_flavor(version: Option<&str>) -> &'static str {
    match major(version) {
        Some(value) if value >= 2 => "v2",
        Some(1) => "v1",
        _ => "unknown",
    }
}

fn config_template(version: Option<&str>) -> String {
    let flavor = schema_flavor(version);
    let version_line = match version {
        Some(version) => format!("  // OpenCode v{version} · schema {flavor}（由 Relay 创建）\n"),
        None => "  // OpenCode 配置（由 Relay 创建；未检测到版本，按 V2 写入）\n".to_string(),
    };

    match flavor {
        "v2" => format!(
            "{{\n{version_line}  // schema: {SCHEMA_URL}\n  \"$schema\": \"{SCHEMA_URL}\",\n  \"providers\": {{}}\n}}\n"
        ),
        "v1" => format!(
            "{{\n{version_line}  // schema: {SCHEMA_URL}\n  \"$schema\": \"{SCHEMA_URL}\",\n  \"provider\": {{}}\n}}\n"
        ),
        _ => format!(
            "{{\n{version_line}  // schema: {SCHEMA_URL}\n  \"$schema\": \"{SCHEMA_URL}\",\n  \"providers\": {{}}\n}}\n"
        ),
    }
}

/// Create a minimal, valid OpenCode config for the installed version.
///
/// Never overwrites an existing file. Returns the absolute path.
pub fn create_config(path: &Path) -> Result<String, String> {
    let path = resolve_tilde(&path.to_string_lossy());
    if path.exists() {
        return Err(format!("文件已存在：{}", path.display()));
    }
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    if extension != "json" && extension != "jsonc" {
        return Err("配置文件名必须以 .json 或 .jsonc 结尾".into());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("创建目录失败：{err}"))?;
    }

    let version = detect_opencode_version();
    let mut content = config_template(version.as_deref());
    if extension == "json" {
        content = content
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
    }
    write_bytes(&path, content.as_bytes())?;
    Ok(path.to_string_lossy().to_string())
}

/// Add an empty V2 `providers` block to a config that has neither
/// `providers` nor the deprecated `provider` key.
pub fn ensure_providers(path: &Path) -> Result<bool, String> {
    let text = std::fs::read_to_string(path).map_err(|err| format!("读取配置失败：{err}"))?;
    let Some(updated) = inject_providers(&text)? else {
        return Ok(false);
    };
    let _ = crate::writeback::create_snapshot(path, "ensure-providers", None);
    crate::writeback::write_atomic_preserve(path, updated.as_bytes())?;
    Ok(true)
}

fn inject_providers(text: &str) -> Result<Option<String>, String> {
    let value: serde_json::Value = jsonc_parser::parse_to_serde_value(text, &Default::default())
        .map_err(|err| format!("JSONC 解析失败：{err}"))?;
    let object = value.as_object().ok_or("配置根节点不是对象")?;
    if object.contains_key("providers") || object.contains_key("provider") {
        return Ok(None);
    }

    let close = text.rfind('}').ok_or("找不到根对象的结尾")?;
    let before = &text[..close];
    let trimmed = before.trim_end();
    let empty_object = trimmed.ends_with('{');
    let last = trimmed.chars().last().unwrap_or('{');
    let value_end = matches!(last, '"' | '}' | ']' | '0'..='9' | 'e' | 'l');
    if !empty_object && !value_end {
        return Err("配置以注释结尾，请手动添加 providers 块".into());
    }
    let needs_comma = !empty_object && !trimmed.ends_with(',');
    let insertion = if needs_comma {
        ",\n  \"providers\": {}\n"
    } else {
        "\n  \"providers\": {}\n"
    };
    let mut updated = String::with_capacity(text.len() + insertion.len());
    updated.push_str(before);
    updated.push_str(insertion);
    updated.push_str(&text[close..]);

    jsonc_parser::parse_to_serde_value::<serde_json::Value>(&updated, &Default::default())
        .map_err(|err| format!("补全后解析失败：{err}"))?;
    Ok(Some(updated))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_versions() {
        assert_eq!(extract_version("opencode v2.3.2"), Some("2.3.2".into()));
        assert_eq!(extract_version("1.0.0-beta.3"), Some("1.0.0".into()));
        assert_eq!(extract_version("no version"), None);
    }

    #[test]
    fn v2_template_has_schema_and_providers() {
        let text = config_template(Some("2.3.2"));
        assert!(text.contains("\"$schema\": \"https://opencode.ai/config.json\""));
        assert!(text.contains("\"providers\": {}"));
        assert!(!text.contains("\"provider\": {}"));
        assert!(text.contains("OpenCode v2.3.2"));
    }

    #[test]
    fn v1_template_uses_provider() {
        let text = config_template(Some("1.9.0"));
        assert!(text.contains("\"provider\": {}"));
        assert!(!text.contains("\"providers\": {}"));
    }

    #[test]
    fn injects_providers_into_minimal_config() {
        let text = "{\n  // note\n  \"$schema\": \"https://opencode.ai/config.json\"\n}\n";
        let updated = inject_providers(text).unwrap().unwrap();
        assert!(updated.contains("\"providers\": {}"));
        let parsed: serde_json::Value =
            jsonc_parser::parse_to_serde_value(&updated, &Default::default()).unwrap();
        assert!(parsed.get("providers").is_some());
        assert!(inject_providers(&updated).unwrap().is_none());
    }

    #[test]
    fn unknown_template_defaults_to_v2_structure() {
        let text = config_template(None);
        assert!(text.contains("\"$schema\""));
        assert!(text.contains("\"providers\": {}"));
        assert!(text.contains("按 V2 写入"));
    }
}

#[cfg(test)]
mod detect_tests {
    use super::*;

    /// Manual check: prints the resolved opencode binary (works even without
    /// the terminal PATH, e.g. under a GUI app environment).
    #[test]
    #[ignore]
    fn print_opencode_detection() {
        println!("located: {:?}", locate_opencode());
        println!("info: {:?}", opencode_info());
    }
}
