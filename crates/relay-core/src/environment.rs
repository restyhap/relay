use crate::create::{create_config, ensure_providers, opencode_info, schema_flavor, OpencodeInfo};
use crate::discovery::discover;
use crate::scan::scan;
use crate::store::{data_dir, now_secs, read_json, write_json};
use crate::types::Scope;
use serde::Deserialize;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentReport {
    pub os: String,
    pub arch: String,
    pub os_label: String,
    pub shell: Option<String>,
    pub opencode: Option<OpencodeInfo>,
    pub install_command: String,
    /// shell | npm | manual
    pub install_kind: String,
    pub config_path: String,
    pub config_exists: bool,
    pub config_flavor: String,
    /// Flavor that the installed OpenCode version expects.
    pub recommended_flavor: String,
    /// V1 config + V2 installed: migration is available but optional.
    pub upgrade_available: bool,
    /// V2 native config + V1 installed: V1 cannot read it.
    pub config_incompatible: bool,
    pub previous_version: Option<String>,
    pub version_changed: bool,
    pub config_created: bool,
    pub config_repaired: bool,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallResult {
    pub ok: bool,
    pub command: String,
    pub output: String,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub environment: EnvironmentReport,
}

fn os_label() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    }
}

fn install_spec() -> (String, &'static str) {
    match std::env::consts::OS {
        "windows" => ("npm install -g @opencode/cli".into(), "npm"),
        "macos" | "linux" => (
            "curl -fsSL https://opencode.ai/v2/install | bash".into(),
            "shell",
        ),
        _ => (String::new(), "manual"),
    }
}

fn current_shell() -> Option<String> {
    if cfg!(windows) {
        std::env::var("COMSPEC").ok()
    } else {
        std::env::var("SHELL").ok()
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeState {
    opencode_version: Option<String>,
    updated_at: u64,
}

fn runtime_path() -> std::path::PathBuf {
    data_dir().join("runtime.json")
}

fn major_of(version: Option<&str>) -> Option<u64> {
    version?.split('.').next()?.parse().ok()
}

fn record_version(current: Option<&str>) -> Option<String> {
    let path = runtime_path();
    let previous = read_json::<RuntimeState>(&path).and_then(|state| state.opencode_version);
    if let Some(current) = current {
        if previous.as_deref() != Some(current) {
            let _ = write_json(
                &path,
                &RuntimeState {
                    opencode_version: Some(current.to_string()),
                    updated_at: now_secs(),
                },
            );
        }
    }
    previous
}

fn find_config(project_dir: Option<&Path>) -> (Option<crate::types::ConfigFile>, String) {
    let files = discover(project_dir.map(PathBuf::from));
    let existing = files.iter().find(|file| file.exists).cloned();
    let creation = files
        .iter()
        .find(|file| file.scope == Scope::Env)
        .or_else(|| files.iter().find(|file| file.scope == Scope::Global))
        .cloned();

    let path = existing
        .as_ref()
        .map(|file| file.path.clone())
        .or_else(|| creation.map(|file| file.path))
        .unwrap_or_else(|| "~/.config/opencode/opencode.jsonc".into());
    (existing, path)
}

pub fn detect_environment(project_dir: Option<PathBuf>) -> EnvironmentReport {
    let opencode = opencode_info();
    let (existing, config_path) = find_config(project_dir.as_deref());
    let config_exists = existing.is_some();
    let config_flavor = existing
        .as_ref()
        .map(|file| {
            let summary = scan(file);
            match summary.schema_version {
                crate::types::SchemaVersion::V1 => "v1".to_string(),
                crate::types::SchemaVersion::V2 => "v2".to_string(),
                crate::types::SchemaVersion::Unknown => "unknown".to_string(),
            }
        })
        .unwrap_or_else(|| "unknown".into());
    let (install_command, install_kind) = install_spec();
    let recommended_flavor =
        schema_flavor(opencode.as_ref().and_then(|info| info.version.as_deref())).to_string();
    let previous_version =
        record_version(opencode.as_ref().and_then(|info| info.version.as_deref()));
    let current_version = opencode.as_ref().and_then(|info| info.version.as_deref());
    let version_changed = match (
        major_of(previous_version.as_deref()),
        major_of(current_version),
    ) {
        (Some(before), Some(after)) => before != after,
        _ => false,
    };
    let upgrade_available = config_exists && config_flavor == "v1" && recommended_flavor == "v2";
    let config_incompatible = config_exists && config_flavor == "v2" && recommended_flavor == "v1";

    let mut notes = Vec::new();
    if opencode.is_none() {
        notes.push("未检测到 OpenCode CLI；请先安装。".to_string());
    }
    if !config_exists {
        notes.push("尚未找到 OpenCode 配置文件；安装后会自动创建。".to_string());
    }
    if version_changed {
        notes.push(format!(
            "检测到 OpenCode 版本变化：{} → {}。",
            previous_version.as_deref().unwrap_or("未知"),
            current_version.unwrap_or("未知")
        ));
    }
    if config_flavor == "v1" && !upgrade_available {
        notes.push("检测到 V1 配置；Relay 会按 V1 兼容读写。".to_string());
    }
    if upgrade_available {
        notes.push(
            "OpenCode 已是 V2，配置仍是 V1 写法；V2 可直接读取，可在诊断页迁移为 V2 原生格式。"
                .to_string(),
        );
    }
    if config_incompatible {
        notes.push(
            "当前配置是 V2 原生格式，V1 无法读取；请升级到 V2，或从快照恢复 V1 配置。".to_string(),
        );
    }
    if cfg!(windows) && install_kind == "npm" {
        notes.push("Windows 原生 V2 需要 Node.js/npm；也可以使用官方 standalone zip。".to_string());
    }

    EnvironmentReport {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        os_label: os_label().to_string(),
        shell: current_shell(),
        opencode,
        install_command,
        install_kind: install_kind.to_string(),
        config_path,
        config_exists,
        config_flavor,
        recommended_flavor,
        upgrade_available,
        config_incompatible,
        previous_version,
        version_changed,
        config_created: false,
        config_repaired: false,
        notes,
    }
}

/// Detect the environment and silently create a minimal config when OpenCode
/// is installed and no config exists anywhere.
pub fn bootstrap_environment(
    project_dir: Option<PathBuf>,
    create_missing: bool,
) -> EnvironmentReport {
    let mut report = detect_environment(project_dir);
    if create_missing && report.opencode.is_some() && !report.config_exists {
        let path = Path::new(&report.config_path);
        match create_config(path) {
            Ok(_) => {
                report.config_exists = true;
                report.config_created = true;
                report.config_flavor = schema_flavor(
                    report
                        .opencode
                        .as_ref()
                        .and_then(|info| info.version.as_deref()),
                )
                .to_string();
                report
                    .notes
                    .push(format!("已自动创建配置：{}", report.config_path));
            }
            Err(err) => {
                report.notes.push(format!("自动创建配置失败：{err}"));
            }
        }
    }

    // Repair a minimal Relay-created config that predates the providers template.
    if report.config_exists && report.config_flavor == "unknown" {
        let flavor = schema_flavor(
            report
                .opencode
                .as_ref()
                .and_then(|info| info.version.as_deref()),
        );
        if flavor != "v1" {
            let path = Path::new(&report.config_path);
            if let Ok(text) = std::fs::read_to_string(path) {
                if text.contains("由 Relay 创建") && ensure_providers(path).unwrap_or(false) {
                    report.config_repaired = true;
                    report.config_flavor = "v2".into();
                    report
                        .notes
                        .push(format!("已补全 providers 块：{}", report.config_path));
                }
            }
        }
    }
    report
}

/// Run the fixed, platform-specific OpenCode V2 install command.
pub fn install_opencode() -> InstallResult {
    let (command, _kind) = install_spec();
    if command.is_empty() {
        let environment = bootstrap_environment(None, true);
        return InstallResult {
            ok: false,
            command,
            output: String::new(),
            exit_code: None,
            error: Some("当前平台没有可用的自动安装命令；请使用官方 standalone 包。".into()),
            environment,
        };
    }

    let output = if cfg!(windows) {
        Command::new("cmd").args(["/C", &command]).output()
    } else {
        Command::new("sh").args(["-c", &command]).output()
    };

    let (exit_code, text, error) = match output {
        Ok(output) => (
            output.status.code(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
            if output.status.success() {
                None
            } else {
                Some(format!("安装命令退出码：{:?}", output.status.code()))
            },
        ),
        Err(err) => (
            None,
            String::new(),
            Some(format!("执行安装命令失败：{err}")),
        ),
    };

    let environment = bootstrap_environment(None, true);
    let ok = environment.opencode.is_some() && error.is_none();
    let error = if ok {
        None
    } else {
        error.or_else(|| Some("安装后仍未检测到 opencode 命令；请检查 PATH。".into()))
    };

    InstallResult {
        ok,
        command,
        output: truncate(&text, 20_000),
        exit_code,
        error,
        environment,
    }
}

fn truncate(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push_str("\n…（输出已截断）");
    }
    out
}
