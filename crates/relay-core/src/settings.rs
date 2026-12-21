use crate::store::{data_dir, now_millis, read_json, sha256_hex, write_json};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GatewaySettings {
    pub port: u16,
    pub bind: String,
    pub token: String,
    pub autostart: bool,
    pub allow_anonymous: bool,
    pub request_log: bool,
    pub prompt_log: bool,
    /// Extra attempts per target after the first failure.
    pub retry: u32,
    pub connect_timeout_secs: u64,
    pub timeout_secs: u64,
    /// Consecutive failures before a provider is skipped.
    pub breaker_threshold: u32,
    pub breaker_cooldown_secs: u64,
}

impl Default for GatewaySettings {
    fn default() -> Self {
        Self {
            port: 4010,
            bind: "127.0.0.1".into(),
            token: default_token(),
            autostart: false,
            allow_anonymous: true,
            request_log: true,
            prompt_log: false,
            retry: 1,
            connect_timeout_secs: 8,
            timeout_secs: 120,
            breaker_threshold: 5,
            breaker_cooldown_secs: 30,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WritebackSettings {
    /// global | project | both
    pub scope: String,
    pub backups: usize,
    pub verify: bool,
    pub auto_apply: bool,
}

impl Default for WritebackSettings {
    fn default() -> Self {
        Self {
            scope: "global".into(),
            backups: 20,
            verify: true,
            auto_apply: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScoringSettings {
    pub show_low_confidence: bool,
    pub show_inferred: bool,
    pub decay: bool,
}

impl Default for ScoringSettings {
    fn default() -> Self {
        Self {
            show_low_confidence: false,
            show_inferred: true,
            decay: true,
        }
    }
}

/// 模型生命周期与自动发现策略。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LifecycleSettings {
    /// 后台周期扫描开关（启动后首扫仍会执行）。
    pub scan_enabled: bool,
    pub scan_interval_hours: u64,
    /// 连续确认缺失多少次才判定为 delisted。
    pub confirm_misses: u32,
    /// 是否自动禁用“endpoint 证据 + 确认次数达标”的下架模型。
    pub auto_disable: bool,
    /// 新发现的模型是否自动写入配置（一律 `disabled: true`）。
    pub auto_add: bool,
    /// none | free：新模型自动启用策略（仅默认值，付费永不自动启用）。
    pub auto_enable: String,
}

impl Default for LifecycleSettings {
    fn default() -> Self {
        Self {
            scan_enabled: true,
            scan_interval_hours: 6,
            confirm_misses: 2,
            auto_disable: false,
            auto_add: true,
            auto_enable: "free".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub language: String,
    pub theme: String,
    pub autostart: bool,
    pub start_hidden: bool,
    pub close_to_tray: bool,
    pub show_tray: bool,
    pub notifications: bool,
    /// How long a toast stays on screen, in milliseconds.
    pub toast_ms: u64,
    pub project_dir: Option<String>,
    pub gateway: GatewaySettings,
    pub writeback: WritebackSettings,
    pub scoring: ScoringSettings,
    pub lifecycle: LifecycleSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: "auto".into(),
            theme: "light".into(),
            autostart: false,
            start_hidden: false,
            close_to_tray: true,
            show_tray: true,
            notifications: true,
            toast_ms: 2000,
            project_dir: None,
            gateway: GatewaySettings::default(),
            writeback: WritebackSettings::default(),
            scoring: ScoringSettings::default(),
            lifecycle: LifecycleSettings::default(),
        }
    }
}

fn default_token() -> String {
    sha256_hex(format!("relay-{}-{}", std::process::id(), now_millis()).as_bytes())[..32]
        .to_string()
}

pub fn settings_path() -> PathBuf {
    data_dir().join("settings.json")
}

pub fn load_settings() -> Settings {
    let path = settings_path();
    if let Some(settings) = read_json::<Settings>(&path) {
        return settings;
    }
    let settings = Settings::default();
    let _ = write_json(&path, &settings);
    settings
}

pub fn save_settings(settings: &Settings) -> Result<(), String> {
    write_json(&settings_path(), settings)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppPaths {
    pub data_dir: String,
    pub cache_dir: String,
    pub settings_file: String,
    pub catalog_file: String,
    pub scores_file: String,
    pub pipelines_file: String,
    pub snapshots_dir: String,
}

pub fn app_paths() -> AppPaths {
    let data = data_dir();
    let cache = dirs::cache_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("relay");
    AppPaths {
        data_dir: data.to_string_lossy().to_string(),
        cache_dir: cache.to_string_lossy().to_string(),
        settings_file: data.join("settings.json").to_string_lossy().to_string(),
        catalog_file: data.join("catalog.json").to_string_lossy().to_string(),
        scores_file: data.join("scores.json").to_string_lossy().to_string(),
        pipelines_file: data.join("pipelines.json").to_string_lossy().to_string(),
        snapshots_dir: data.join("snapshots").to_string_lossy().to_string(),
    }
}

pub fn ensure_app_dir() -> Result<PathBuf, String> {
    let dir = data_dir();
    std::fs::create_dir_all(&dir).map_err(|err| format!("创建应用目录失败：{err}"))?;
    Ok(dir)
}

pub fn path_exists(path: &str) -> bool {
    Path::new(path).exists()
}
