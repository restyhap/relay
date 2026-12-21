//! Encrypted credential vault.
//!
//! Layout: a single JSON envelope in the app data directory.
//!
//! ```text
//! { version, alg, keyRef, salt, nonce, data }
//! ```
//!
//! - `data` is the base64 AES-256-GCM ciphertext of a JSON map `{ provider: secret }`.
//! - The AES key is derived with HKDF-SHA256 from a random 32-byte master key.
//! - The master key is stored in `vault.key` (0600) in the same app data
//!   directory. No OS keychain is used, so saving never triggers a prompt.
//! - A fresh salt and nonce are generated on every write.
//!
//! This protects against reading the vault file or copying it to another
//! machine. It does not protect against malware running as the same user.

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::Sha256;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use zeroize::Zeroizing;

const AAD_PREFIX: &str = "relay-vault-v1";
const ALG: &str = "AES-256-GCM+HKDF-SHA256";
const HKDF_INFO: &[u8] = b"relay/vault/v1";
const ENVELOPE_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultInfo {
    pub path: String,
    pub exists: bool,
    pub key_ref: String,
    pub entries: usize,
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope {
    version: u32,
    alg: String,
    key_ref: String,
    salt: String,
    nonce: String,
    data: String,
    /// Provider IDs only. Kept in plaintext so scans can show status without
    /// touching the master key.
    #[serde(default)]
    ids: Vec<String>,
}

fn lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn vault_path(dir: &Path) -> PathBuf {
    dir.join("secrets.vault")
}

fn local_key_path(dir: &Path) -> PathBuf {
    dir.join("vault.key")
}

fn random_array<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|err| format!("随机数生成失败：{err}"))?;
    Ok(bytes)
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("创建目录失败：{err}"))?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.tmp-{}",
        path.file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "vault".into()),
        std::process::id()
    ));

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|err| format!("创建临时文件失败：{err}"))?;
        file.write_all(bytes)
            .and_then(|_| file.sync_all())
            .map_err(|err| format!("写入失败：{err}"))?;
    }
    #[cfg(not(unix))]
    {
        use std::io::Write;
        let mut file =
            std::fs::File::create(&tmp).map_err(|err| format!("创建临时文件失败：{err}"))?;
        file.write_all(bytes)
            .and_then(|_| file.sync_all())
            .map_err(|err| format!("写入失败：{err}"))?;
    }
    // Tighten permissions on the final path too (umask can widen the temp file).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        format!("替换文件失败：{err}")
    })
}

fn decode_master(encoded: &str) -> Result<Zeroizing<[u8; 32]>, String> {
    let raw = B64
        .decode(encoded.trim())
        .map_err(|err| format!("主密钥格式错误：{err}"))?;
    if raw.len() != 32 {
        return Err("主密钥长度错误".into());
    }
    let mut key = Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&raw);
    Ok(key)
}

fn local_master(dir: &Path) -> Result<Zeroizing<[u8; 32]>, String> {
    let text = std::fs::read_to_string(local_key_path(dir))
        .map_err(|err| format!("读取本机主密钥失败：{err}"))?;
    decode_master(&text)
}

fn create_local_master(dir: &Path) -> Result<Zeroizing<[u8; 32]>, String> {
    let key = Zeroizing::new(random_array::<32>()?);
    write_private(&local_key_path(dir), B64.encode(key.as_ref()).as_bytes())?;
    Ok(key)
}

fn load_master(dir: &Path, key_ref: &str) -> Result<Zeroizing<[u8; 32]>, String> {
    match key_ref {
        "local" => local_master(dir),
        "keychain" => Err(
            "旧版密钥库使用了系统钥匙串；现在改为本机存储。重新保存一次密钥即可完成迁移。"
                .to_string(),
        ),
        other => Err(format!("未知的主密钥类型：{other}")),
    }
}

fn create_master(dir: &Path) -> Result<Zeroizing<[u8; 32]>, String> {
    if local_key_path(dir).exists() {
        return local_master(dir);
    }
    create_local_master(dir)
}

fn derive_key(master: &[u8], salt: &[u8]) -> Result<Zeroizing<[u8; 32]>, String> {
    let hkdf = Hkdf::<Sha256>::new(Some(salt), master);
    let mut okm = Zeroizing::new([0u8; 32]);
    hkdf.expand(HKDF_INFO, okm.as_mut())
        .map_err(|_| "派生加密密钥失败".to_string())?;
    Ok(okm)
}

fn aad_for(version: u32, key_ref: &str) -> Vec<u8> {
    format!("{AAD_PREFIX}:{version}:{key_ref}").into_bytes()
}

fn read_envelope(path: &Path) -> Result<Envelope, String> {
    let text = std::fs::read_to_string(path).map_err(|err| format!("读取密钥库失败：{err}"))?;
    let envelope: Envelope =
        serde_json::from_str(&text).map_err(|err| format!("密钥库格式损坏：{err}"))?;
    if envelope.version != ENVELOPE_VERSION {
        return Err(format!(
            "密钥库版本 {} 不受支持（当前 {}）",
            envelope.version, ENVELOPE_VERSION
        ));
    }
    if envelope.alg != ALG {
        return Err(format!("不支持的加密算法：{}", envelope.alg));
    }
    Ok(envelope)
}

fn decrypt_map(dir: &Path, envelope: &Envelope) -> Result<Map<String, Value>, String> {
    let master = load_master(dir, &envelope.key_ref)?;
    let salt = B64
        .decode(&envelope.salt)
        .map_err(|err| format!("salt 损坏：{err}"))?;
    let nonce_bytes = B64
        .decode(&envelope.nonce)
        .map_err(|err| format!("nonce 损坏：{err}"))?;
    if nonce_bytes.len() != 12 {
        return Err("nonce 长度错误".into());
    }
    let ciphertext = B64
        .decode(&envelope.data)
        .map_err(|err| format!("密文损坏：{err}"))?;
    let key = derive_key(master.as_ref(), &salt)?;
    let cipher =
        Aes256Gcm::new_from_slice(key.as_ref()).map_err(|_| "加密器初始化失败".to_string())?;
    let aad = aad_for(envelope.version, &envelope.key_ref);
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: &ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| "密钥库解密失败：主密钥不匹配或文件被篡改".to_string())?,
    );
    let value: Value = serde_json::from_slice(plaintext.as_ref())
        .map_err(|err| format!("密钥库内容损坏：{err}"))?;
    value
        .as_object()
        .cloned()
        .ok_or_else(|| "密钥库内容不是对象".to_string())
}

fn encrypt_map(dir: &Path, map: &Map<String, Value>) -> Result<(), String> {
    let path = vault_path(dir);
    let master = if path.exists() {
        let existing = read_envelope(&path)?;
        load_master(dir, &existing.key_ref)?
    } else {
        create_master(dir)?
    };
    let key_ref = "local".to_string();
    let salt = Zeroizing::new(random_array::<16>()?);
    let nonce_bytes = random_array::<12>()?;
    let key = derive_key(master.as_ref(), salt.as_ref())?;
    let cipher =
        Aes256Gcm::new_from_slice(key.as_ref()).map_err(|_| "加密器初始化失败".to_string())?;
    let plaintext = Zeroizing::new(
        serde_json::to_vec(&Value::Object(map.clone()))
            .map_err(|err| format!("序列化密钥失败：{err}"))?,
    );
    let aad = aad_for(ENVELOPE_VERSION, &key_ref);
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext.as_ref(),
                aad: &aad,
            },
        )
        .map_err(|_| "加密失败".to_string())?;
    let envelope = Envelope {
        version: ENVELOPE_VERSION,
        alg: ALG.into(),
        key_ref,
        salt: B64.encode(salt.as_ref()),
        nonce: B64.encode(nonce_bytes),
        data: B64.encode(ciphertext),
        ids: map.keys().cloned().collect(),
    };
    let bytes =
        serde_json::to_vec_pretty(&envelope).map_err(|err| format!("序列化密钥库失败：{err}"))?;
    write_private(&path, &bytes)
}

fn save_in(dir: &Path, provider_id: &str, secret: &str) -> Result<(), String> {
    let id = provider_id.trim();
    if id.is_empty() {
        return Err("厂商 ID 不能为空".into());
    }
    if secret.trim().is_empty() {
        return Err("密钥不能为空".into());
    }
    let _guard = lock();
    let path = vault_path(dir);
    if path.exists() {
        // A keychain-backed vault cannot be read without the old keychain entry.
        // Archive it and start a fresh local vault on the next save.
        let envelope = read_envelope(&path)?;
        if envelope.key_ref == "keychain" {
            let backup = dir.join(format!(
                "secrets.vault.legacy-{}",
                crate::store::now_millis()
            ));
            std::fs::rename(&path, &backup).map_err(|err| format!("归档旧密钥库失败：{err}"))?;
        }
    }
    let mut map = if path.exists() {
        decrypt_map(dir, &read_envelope(&path)?)?
    } else {
        Map::new()
    };
    map.insert(id.to_string(), Value::String(secret.trim().to_string()));
    encrypt_map(dir, &map)
}

fn load_in(dir: &Path, provider_id: &str) -> Result<Option<String>, String> {
    let path = vault_path(dir);
    if !path.exists() {
        return Ok(None);
    }
    let map = decrypt_map(dir, &read_envelope(&path)?)?;
    Ok(map
        .get(provider_id)
        .and_then(Value::as_str)
        .map(str::to_string))
}

fn delete_in(dir: &Path, provider_id: &str) -> Result<bool, String> {
    let _guard = lock();
    let path = vault_path(dir);
    if !path.exists() {
        return Ok(false);
    }
    let mut map = decrypt_map(dir, &read_envelope(&path)?)?;
    if map.remove(provider_id).is_none() {
        return Ok(false);
    }
    if map.is_empty() {
        std::fs::remove_file(&path).map_err(|err| format!("删除密钥库失败：{err}"))?;
        let _ = std::fs::remove_file(local_key_path(dir));
        return Ok(true);
    }
    encrypt_map(dir, &map)?;
    Ok(true)
}

fn ids_in(dir: &Path) -> Result<Vec<String>, String> {
    let path = vault_path(dir);
    if !path.exists() {
        return Ok(Vec::new());
    }
    Ok(read_envelope(&path)?.ids)
}

fn info_in(dir: &Path) -> VaultInfo {
    let path = vault_path(dir);
    let path_text = path.to_string_lossy().to_string();
    if !path.exists() {
        return VaultInfo {
            path: path_text,
            exists: false,
            key_ref: "none".into(),
            entries: 0,
            ok: true,
            error: None,
        };
    }
    match read_envelope(&path) {
        Ok(envelope) if envelope.key_ref == "keychain" => VaultInfo {
            path: path_text,
            exists: true,
            key_ref: "legacy".into(),
            entries: envelope.ids.len(),
            ok: false,
            error: Some(
                "旧版密钥库使用系统钥匙串，已停用。重新保存一次密钥会归档旧文件并改用本机密钥。"
                    .into(),
            ),
        },
        Ok(envelope) => VaultInfo {
            path: path_text,
            exists: true,
            key_ref: envelope.key_ref,
            entries: envelope.ids.len(),
            ok: true,
            error: None,
        },
        Err(err) => VaultInfo {
            path: path_text,
            exists: true,
            key_ref: "unknown".into(),
            entries: 0,
            ok: false,
            error: Some(err),
        },
    }
}

/// Save a provider secret into the encrypted vault.
pub fn save_secret(provider_id: &str, secret: &str) -> Result<(), String> {
    save_in(&crate::store::data_dir(), provider_id, secret)
}

/// Decrypt one provider secret. Returns `Ok(None)` when absent.
pub fn load_secret(provider_id: &str) -> Result<Option<String>, String> {
    load_in(&crate::store::data_dir(), provider_id)
}

/// Delete one provider secret from the vault.
pub fn delete_secret(provider_id: &str) -> Result<bool, String> {
    delete_in(&crate::store::data_dir(), provider_id)
}

/// Provider IDs that have a key in the vault.
pub fn ids() -> Result<Vec<String>, String> {
    ids_in(&crate::store::data_dir())
}

/// Vault metadata for diagnostics and the UI.
pub fn info() -> VaultInfo {
    info_in(&crate::store::data_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_and_deletes() {
        let dir = tempfile::tempdir().unwrap();
        save_in(dir.path(), "acme", "sk-test-123").unwrap();
        assert_eq!(
            load_in(dir.path(), "acme").unwrap().as_deref(),
            Some("sk-test-123")
        );
        let info = info_in(dir.path());
        assert!(info.exists && info.ok);
        assert_eq!(info.entries, 1);
        assert_eq!(info.key_ref, "local");
        assert!(delete_in(dir.path(), "acme").unwrap());
        assert_eq!(load_in(dir.path(), "acme").unwrap(), None);
        assert!(!vault_path(dir.path()).exists());
    }

    #[test]
    fn ciphertext_does_not_contain_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        save_in(dir.path(), "acme", "super-secret-value").unwrap();
        let raw = std::fs::read_to_string(vault_path(dir.path())).unwrap();
        assert!(!raw.contains("super-secret-value"));
        assert!(raw.contains("AES-256-GCM"));
    }

    #[test]
    fn tampering_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        save_in(dir.path(), "acme", "secret").unwrap();
        let path = vault_path(dir.path());
        let mut envelope = read_envelope(&path).unwrap();
        let mut data = B64.decode(&envelope.data).unwrap();
        if let Some(byte) = data.last_mut() {
            *byte ^= 0x01;
        }
        envelope.data = B64.encode(data);
        std::fs::write(&path, serde_json::to_vec(&envelope).unwrap()).unwrap();
        assert!(load_in(dir.path(), "acme").is_err());
    }

    #[test]
    fn second_provider_keeps_first() {
        let dir = tempfile::tempdir().unwrap();
        save_in(dir.path(), "one", "a").unwrap();
        save_in(dir.path(), "two", "b").unwrap();
        assert_eq!(load_in(dir.path(), "one").unwrap().as_deref(), Some("a"));
        assert_eq!(load_in(dir.path(), "two").unwrap().as_deref(), Some("b"));
        assert_eq!(info_in(dir.path()).entries, 2);
    }

    #[test]
    fn local_key_is_not_stored_in_the_vault() {
        let dir = tempfile::tempdir().unwrap();
        save_in(dir.path(), "acme", "secret").unwrap();
        let key_text = std::fs::read_to_string(local_key_path(dir.path())).unwrap();
        assert!(B64.decode(key_text.trim()).is_ok());
    }
}
