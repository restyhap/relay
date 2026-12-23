//! 真实模型调用类探测的厂商级串行保护。
//!
//! 同一厂商的“重新测试 / 测试免费 / 配置体检 / 单次深度测试”会共享一个
//! 许可：同一时刻只有一个后台模块向该厂商发送真实调用，避免并发请求触发
//! 限流或互相抢占配额，导致最终判定被其它模块干扰。其它纯列表读取在检测
//! 期间会主动避让（见 availability）。

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

static PROVIDERS: OnceLock<Mutex<HashMap<String, Arc<Semaphore>>>> = OnceLock::new();

fn provider_key(config_path: &Path, provider_id: &str) -> String {
    let resolved = std::fs::canonicalize(config_path).unwrap_or_else(|_| config_path.to_path_buf());
    format!("{}|{}", resolved.to_string_lossy(), provider_id)
}

fn semaphore_for(config_path: &Path, provider_id: &str) -> Arc<Semaphore> {
    let registry = PROVIDERS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = registry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.entry(provider_key(config_path, provider_id))
        .or_insert_with(|| Arc::new(Semaphore::new(1)))
        .clone()
}

/// 排队取得厂商保护许可；前一个真实调用任务结束后才会返回。
pub async fn acquire(config_path: &Path, provider_id: &str) -> OwnedSemaphorePermit {
    let semaphore = semaphore_for(config_path, provider_id);
    semaphore
        .acquire_owned()
        .await
        .unwrap_or_else(|_| unreachable!("厂商保护信号量不会被关闭"))
}

/// 不等待地尝试取得许可；已被其它探测占用时返回 None。
pub fn try_acquire(config_path: &Path, provider_id: &str) -> Option<OwnedSemaphorePermit> {
    let semaphore = semaphore_for(config_path, provider_id);
    semaphore.try_acquire_owned().ok()
}

/// 该厂商当前是否有真实调用类探测正在执行。
pub fn is_busy(config_path: &Path, provider_id: &str) -> bool {
    try_acquire(config_path, provider_id).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn serializes_same_provider() {
        let path = Path::new("/tmp/relay-probe-guard-test.jsonc");
        let guard = acquire(path, "guard-test-provider").await;
        assert!(is_busy(path, "guard-test-provider"));
        assert!(try_acquire(path, "guard-test-provider").is_none());
        drop(guard);
        assert!(!is_busy(path, "guard-test-provider"));
    }
}
