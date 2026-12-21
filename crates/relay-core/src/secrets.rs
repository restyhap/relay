use crate::scan::resolve_tilde;
use jsonc_parser::parse_to_serde_value;
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Where a credential came from. Never includes the secret itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialSource {
    Vault,
    File(String),
    Env(String),
    Plaintext,
    None,
}

impl CredentialSource {
    pub fn as_str(&self) -> &str {
        match self {
            CredentialSource::Vault => "vault",
            CredentialSource::File(_) => "file",
            CredentialSource::Env(_) => "env",
            CredentialSource::Plaintext => "plaintext",
            CredentialSource::None => "none",
        }
    }

    pub fn detail(&self) -> Option<String> {
        match self {
            CredentialSource::File(path) => Some(path.clone()),
            CredentialSource::Env(name) => Some(name.clone()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Credential {
    pub secret: Option<String>,
    pub source: CredentialSource,
    pub detail: Option<String>,
}

impl Credential {
    fn none() -> Self {
        Self {
            secret: None,
            source: CredentialSource::None,
            detail: None,
        }
    }
}

// ---------- vault ----------

/// Save a provider secret into the encrypted vault.
pub fn save_secret(provider_id: &str, secret: &str) -> Result<(), String> {
    crate::vault::save_secret(provider_id, secret)
}

/// Read a provider secret from the encrypted vault.
pub fn load_secret(provider_id: &str) -> Option<String> {
    crate::vault::load_secret(provider_id).ok().flatten()
}

/// Delete one provider secret from the vault and remove its managed 0600 file.
pub fn delete_secret(provider_id: &str) -> Result<(), String> {
    crate::vault::delete_secret(provider_id)?;
    let _ = std::fs::remove_file(crate::probe::default_key_path(provider_id));
    Ok(())
}

pub fn secret_exists(provider_id: &str) -> bool {
    // Use the plaintext ID index so opening a dialog never touches the master key.
    crate::vault::ids()
        .map(|ids| ids.iter().any(|id| id == provider_id))
        .unwrap_or(false)
}

// ---------- resolution ----------

/// Resolve a provider's credential.
///
/// Precedence: encrypted vault → config reference (`{file:}` / `{env:}`) → literal.
/// The vault wins because the user explicitly saved it for this app.
pub fn resolve_for_provider(config_path: &Path, provider_id: &str) -> Credential {
    if let Ok(Some(secret)) = crate::vault::load_secret(provider_id) {
        return Credential {
            secret: Some(secret),
            source: CredentialSource::Vault,
            detail: None,
        };
    }

    let text = match std::fs::read_to_string(config_path) {
        Ok(text) => text,
        Err(err) => {
            return Credential {
                secret: None,
                source: CredentialSource::None,
                detail: Some(format!("读取配置失败：{err}")),
            }
        }
    };
    let value: Value = match parse_to_serde_value::<Value>(&text, &Default::default()) {
        Ok(value) => value,
        Err(err) => {
            return Credential {
                secret: None,
                source: CredentialSource::None,
                detail: Some(format!("解析配置失败：{err}")),
            }
        }
    };

    let Some(root) = value.as_object() else {
        return Credential::none();
    };
    let providers = root
        .get("providers")
        .or_else(|| root.get("provider"))
        .and_then(Value::as_object);
    let Some(provider) = providers
        .and_then(|p| p.get(provider_id))
        .and_then(Value::as_object)
    else {
        return Credential::none();
    };

    let container = provider
        .get("settings")
        .or_else(|| provider.get("options"))
        .and_then(Value::as_object);

    if let Some(api_key) = container.and_then(|c| c.get("apiKey")) {
        if let Some(credential) = resolve_value(api_key) {
            return credential;
        }
    }

    if let Some(items) = provider.get("env").and_then(Value::as_array) {
        for name in items.iter().filter_map(Value::as_str) {
            if let Ok(secret) = std::env::var(name) {
                if !secret.trim().is_empty() {
                    return Credential {
                        secret: Some(secret),
                        source: CredentialSource::Env(name.to_string()),
                        detail: Some(name.to_string()),
                    };
                }
            }
        }
    }

    Credential::none()
}

fn resolve_value(value: &Value) -> Option<Credential> {
    match value {
        Value::String(raw) if raw.starts_with("{file:") => {
            let path = raw
                .strip_prefix("{file:")
                .and_then(|rest| rest.strip_suffix('}'))
                .unwrap_or_default()
                .trim()
                .to_string();
            Some(read_file_credential(&path))
        }
        Value::String(raw) if raw.starts_with("{env:") => {
            let name = raw
                .strip_prefix("{env:")
                .and_then(|rest| rest.strip_suffix('}'))
                .unwrap_or_default()
                .trim()
                .to_string();
            Some(read_env_credential(&name))
        }
        Value::String(raw) if !raw.is_empty() => Some(Credential {
            secret: Some(raw.clone()),
            source: CredentialSource::Plaintext,
            detail: None,
        }),
        Value::Object(map) => {
            if let Some(path) = map.get("file").and_then(Value::as_str) {
                return Some(read_file_credential(path));
            }
            if let Some(name) = map.get("env").and_then(Value::as_str) {
                return Some(read_env_credential(name));
            }
            None
        }
        _ => None,
    }
}

fn read_file_credential(path: &str) -> Credential {
    let path = path.to_string();
    match read_key_file(&resolve_tilde(&path)) {
        Ok(secret) => Credential {
            secret: Some(secret),
            source: CredentialSource::File(path.clone()),
            detail: Some(path),
        },
        Err(err) => Credential {
            secret: None,
            source: CredentialSource::File(path.clone()),
            detail: Some(format!("{path}: {err}")),
        },
    }
}

fn read_env_credential(name: &str) -> Credential {
    match std::env::var(name) {
        Ok(secret) if !secret.trim().is_empty() => Credential {
            secret: Some(secret),
            source: CredentialSource::Env(name.to_string()),
            detail: Some(name.to_string()),
        },
        _ => Credential {
            secret: None,
            source: CredentialSource::Env(name.to_string()),
            detail: Some(format!("{name}: 环境变量未设置")),
        },
    }
}

// ---------- key files ----------

/// Read a key file. Supports a raw secret or a single `NAME=value` line.
pub fn read_key_file(path: &Path) -> Result<String, String> {
    let raw = std::fs::read_to_string(path).map_err(|err| format!("读取密钥文件失败：{err}"))?;
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((name, value)) = line.split_once('=') {
            if is_env_name(name) {
                let value = value.trim().trim_matches('"').trim_matches('\'');
                if !value.is_empty() {
                    return Ok(value.to_string());
                }
            }
        }
        let value = line.trim_matches('"').trim_matches('\'');
        if !value.is_empty() {
            return Ok(value.to_string());
        }
    }
    Err("密钥文件为空".into())
}

fn is_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_uppercase() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// Atomically write a key file with `0600` permissions on Unix.
pub fn write_key_file(path: &Path, secret: &str) -> Result<PathBuf, String> {
    let secret = secret.trim();
    if secret.is_empty() {
        return Err("密钥不能为空".into());
    }
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        resolve_tilde(&path.to_string_lossy())
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("创建目录失败：{err}"))?;
    }

    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|err| format!("写入临时文件失败：{err}"))?;
        file.write_all(secret.as_bytes())
            .and_then(|_| file.sync_all())
            .map_err(|err| format!("写入密钥失败：{err}"))?;
    }

    #[cfg(not(unix))]
    {
        let mut file =
            std::fs::File::create(&tmp).map_err(|err| format!("写入临时文件失败：{err}"))?;
        file.write_all(secret.as_bytes())
            .and_then(|_| file.sync_all())
            .map_err(|err| format!("写入密钥失败：{err}"))?;
    }

    std::fs::rename(&tmp, &path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        format!("替换密钥文件失败：{err}")
    })?;

    Ok(path)
}

/// Write the vault secret to a file (used when a config references `{file:...}`).
pub fn export_secret(provider_id: &str, path: &Path) -> Result<PathBuf, String> {
    let secret =
        load_secret(provider_id).ok_or_else(|| "钥匙串中没有该厂商的密钥，请先保存".to_string())?;
    write_key_file(path, &secret)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_name_detection() {
        assert!(is_env_name("OPENROUTER_API_KEY"));
        assert!(is_env_name("A1"));
        assert!(!is_env_name("sk-abc"));
        assert!(!is_env_name("lowercase"));
        assert!(!is_env_name(""));
    }

    #[test]
    fn reads_raw_and_assignment_key_files() {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("raw.key");
        std::fs::write(&raw, "  sk-raw-value\n").unwrap();
        assert_eq!(read_key_file(&raw).unwrap(), "sk-raw-value");

        let assigned = dir.path().join("env.key");
        std::fs::write(&assigned, "# comment\nOPENROUTER_API_KEY=\"sk-assigned\"\n").unwrap();
        assert_eq!(read_key_file(&assigned).unwrap(), "sk-assigned");
    }

    #[test]
    fn writes_private_key_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/provider.key");
        let written = write_key_file(&path, "sk-secret").unwrap();
        assert_eq!(std::fs::read_to_string(&written).unwrap(), "sk-secret");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&written).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;
    use std::path::Path;

    /// Print where each provider's credential comes from and whether it matches
    /// the `{file:...}` key inside the config (manual diagnostic).
    #[test]
    #[ignore]
    fn compare_credentials_with_key_files() {
        let home = std::env::var("HOME").unwrap_or_default();
        let config = Path::new(&format!("{home}/.config/opencode/opencode.jsonc")).to_path_buf();
        let text = std::fs::read_to_string(&config).unwrap();
        let root: serde_json::Value =
            jsonc_parser::parse_to_serde_value(&text, &Default::default()).unwrap();
        let providers = root
            .get("providers")
            .or_else(|| root.get("provider"))
            .and_then(serde_json::Value::as_object)
            .unwrap();
        for id in ["amd", "agnes", "nvidia", "sensenova", "nous"] {
            let credential = resolve_for_provider(&config, id);
            let secret = credential.secret.clone().unwrap_or_default();
            let file_key = providers
                .get(id)
                .and_then(|p| p.get("settings").or_else(|| p.get("options")))
                .and_then(|s| s.get("apiKey"))
                .and_then(serde_json::Value::as_str)
                .and_then(|value| value.strip_prefix("{file:"))
                .and_then(|rest| rest.strip_suffix('}'))
                .map(|path| {
                    std::fs::read_to_string(shellexpand(path))
                        .map(|content| content.trim().to_string())
                        .unwrap_or_default()
                })
                .unwrap_or_default();
            println!(
                "{id}: source={:?} len={} matches_file={}",
                credential.source,
                secret.len(),
                secret == file_key
            );
        }
    }

    fn shellexpand(path: &str) -> String {
        match path.strip_prefix("~/") {
            Some(rest) => format!("{}/{}", std::env::var("HOME").unwrap_or_default(), rest),
            None => path.to_string(),
        }
    }
}
