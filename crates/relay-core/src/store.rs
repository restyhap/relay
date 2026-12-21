use serde::de::DeserializeOwned;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const APP_DIR: &str = "io.github.resty.relay";

pub fn data_dir() -> PathBuf {
    // 允许用 `RELAY_DATA_DIR` 覆盖数据目录（集成测试隔离 / 便携运行）；
    // 普通启动不设置该变量，行为不变。
    if let Some(dir) = std::env::var_os("RELAY_DATA_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_DIR)
}

pub fn ensure_dir(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|err| format!("创建目录失败：{err}"))
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|err| format!("序列化失败：{err}"))?;
    write_bytes(path, &bytes)
}

/// Atomic write: temp file in the same directory → fsync → rename.
pub fn write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.tmp-{}",
        path.file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "relay".into()),
        std::process::id()
    ));
    {
        let mut file =
            std::fs::File::create(&tmp).map_err(|err| format!("创建临时文件失败：{err}"))?;
        file.write_all(bytes)
            .and_then(|_| file.sync_all())
            .map_err(|err| format!("写入失败：{err}"))?;
    }
    std::fs::rename(&tmp, path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        format!("替换文件失败：{err}")
    })
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

pub fn hash_file(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|err| format!("读取文件失败：{err}"))?;
    Ok(sha256_hex(&bytes))
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn short_id(prefix: &str) -> String {
    format!(
        "{}-{}-{}",
        prefix,
        now_millis(),
        &sha256_hex(format!("{}-{}", std::process::id(), now_millis()).as_bytes())[..6]
    )
}
