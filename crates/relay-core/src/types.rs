use serde::{Deserialize, Serialize};
/// Where a config file comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Scope {
    /// `~/.config/opencode/opencode.json(c)`
    Global,
    /// `opencode.json(c)` or `.opencode/opencode.json(c)` in the project tree
    Project,
    /// `$OPENCODE_CONFIG`
    Env,
}

impl Scope {
    pub fn rank(self) -> u8 {
        match self {
            Scope::Env => 0,
            Scope::Project => 1,
            Scope::Global => 2,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Scope::Global => "global",
            Scope::Project => "project",
            Scope::Env => "env",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileFormat {
    Json,
    Jsonc,
}

impl FileFormat {
    pub fn from_path(path: &std::path::Path) -> Self {
        match path.extension().and_then(|s| s.to_str()) {
            Some("jsonc") => FileFormat::Jsonc,
            _ => FileFormat::Json,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigFile {
    /// Absolute path as returned by the OS. The UI shortens `$HOME` for display.
    pub path: String,
    pub scope: Scope,
    pub exists: bool,
    pub format: FileFormat,
    pub modified_ms: Option<u64>,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SchemaVersion {
    V1,
    V2,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WarningLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Warning {
    pub level: WarningLevel,
    pub code: String,
    pub message: String,
    /// Optional provider/model id the warning belongs to.
    pub subject: Option<String>,
}

impl Warning {
    pub fn info(code: &str, message: impl Into<String>) -> Self {
        Self {
            level: WarningLevel::Info,
            code: code.into(),
            message: message.into(),
            subject: None,
        }
    }

    pub fn warn(code: &str, message: impl Into<String>) -> Self {
        Self {
            level: WarningLevel::Warn,
            code: code.into(),
            message: message.into(),
            subject: None,
        }
    }

    pub fn error(code: &str, message: impl Into<String>) -> Self {
        Self {
            level: WarningLevel::Error,
            code: code.into(),
            message: message.into(),
            subject: None,
        }
    }

    pub fn with_subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }
}

/// How the provider authenticates. **Never carries the secret itself.**
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthKind {
    /// No credential found in the config.
    None,
    /// A key is stored in Relay's encrypted vault.
    Vault,
    /// `{file:...}` variable reference.
    FileRef,
    /// `{env:...}` or a provider `env` array.
    EnvRef,
    /// A literal string is present. The value is deliberately dropped.
    Plain,
    /// Only an auth header is configured; value dropped.
    Header,
}

impl AuthKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AuthKind::None => "none",
            AuthKind::Vault => "vault",
            AuthKind::FileRef => "file-ref",
            AuthKind::EnvRef => "env-ref",
            AuthKind::Plain => "plain",
            AuthKind::Header => "header",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub provider_count: usize,
    pub model_count: usize,
    pub enabled_model_count: usize,
    pub disabled_model_count: usize,
}

/// Persisted under each config model's `__relay` object (ignored by OpenCode).
/// Config file is the single source of truth for model state displayed by Relay.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelRelayMeta {
    /// `/models` no longer lists this model (kept in config until manual delete).
    pub delisted: bool,
    /// Batch-introduced free flagship candidate awaiting a View acknowledgement.
    pub auto_imported: bool,
    /// Newly discovered model in the latest `/models` check.
    pub new_model: bool,
    /// Billing annotation from shared classifier or quota errors: free | paid.
    pub billing: Option<String>,
    /// Latest real-use verification result for this model.
    pub retest: Option<ModelRelayRetest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRelayRetest {
    pub status: String,
    pub http_status: Option<u16>,
    pub latency_ms: u64,
    pub attempts: u32,
    pub detail: Option<String>,
    pub listed: Option<bool>,
    pub origin: String,
    pub checked_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSummary {
    /// Key in the provider's `models` map, i.e. what OpenCode shows.
    pub id: String,
    /// `modelID` override sent to the upstream provider.
    pub model_id: Option<String>,
    pub name: Option<String>,
    pub context: Option<u64>,
    pub output: Option<u64>,
    pub input_modalities: Vec<String>,
    pub tools: Option<bool>,
    pub reasoning: Option<bool>,
    pub temperature: Option<bool>,
    pub cost_input: Option<f64>,
    pub cost_output: Option<f64>,
    pub cost_cache_read: Option<f64>,
    pub disabled: bool,
    #[serde(default)]
    pub relay: Option<ModelRelayMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelInfo {
    pub id: String,
    pub name: Option<String>,
    pub context: Option<u64>,
    pub output: Option<u64>,
    pub cost_input: Option<f64>,
    pub cost_output: Option<f64>,
    pub cost_cache_read: Option<f64>,
    /// 是否支持工具调用；厂商元数据里没有时保持 None，不做臆测。
    pub tools: Option<bool>,
    pub reasoning: Option<bool>,
    /// 模型族谱（models.dev `family` 或上游返回的 family）。
    pub family: Option<String>,
    /// 发布日期（Unix 秒）；仅用于“新模型”提示。
    pub release_date: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSummary {
    pub id: String,
    pub name: Option<String>,
    /// V2 `package`
    pub package: Option<String>,
    /// V1 `npm`
    pub npm: Option<String>,
    pub base_url: Option<String>,
    pub auth: AuthKind,
    /// Where the auth marker was found, e.g. `settings.apiKey`. No value.
    pub auth_hint: Option<String>,
    /// File path for `{file:...}` or environment variable name for `{env:...}`.
    /// Never contains the secret itself.
    pub auth_ref: Option<String>,
    /// `Some(true)` if the referenced file exists / env var is set.
    pub auth_ok: Option<bool>,
    pub model_count: usize,
    pub enabled_model_count: usize,
    pub headers_count: usize,
    /// Top-level keys of the provider object, for diagnostics.
    pub raw_keys: Vec<String>,
    pub models: Vec<ModelSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigSummary {
    pub file: ConfigFile,
    pub schema: Option<String>,
    pub schema_version: SchemaVersion,
    pub default_model: Option<String>,
    pub providers: Vec<ProviderSummary>,
    pub warnings: Vec<Warning>,
    pub stats: Stats,
    pub parse_error: Option<String>,
}

impl ConfigSummary {
    pub fn empty(file: ConfigFile, parse_error: Option<String>) -> Self {
        Self {
            file,
            schema: None,
            schema_version: SchemaVersion::Unknown,
            default_model: None,
            providers: Vec::new(),
            warnings: Vec::new(),
            stats: Stats {
                provider_count: 0,
                model_count: 0,
                enabled_model_count: 0,
                disabled_model_count: 0,
            },
            parse_error,
        }
    }
}
