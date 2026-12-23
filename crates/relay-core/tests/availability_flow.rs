//! 端到端验证模型生命周期扫描：真实 HTTP 拉取（本地 mock 上游）→ catalog
//! 状态推进 → 新模型候选写入配置（disabled）→ 连续缺失确认次数与分级。
//!
//! 使用 `RELAY_DATA_DIR` 把 settings/catalog/报告/事件全部隔离到临时目录。

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use relay_core::{ConfigSummary, ModelInfo};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone)]
struct Upstream {
    models: Arc<Mutex<Vec<Value>>>,
}

async fn list_models(State(upstream): State<Upstream>) -> Json<Value> {
    let models = upstream.models.lock().unwrap().clone();
    Json(json!({ "data": models }))
}

fn model_json(id: &str, extra: Value) -> Value {
    let mut base = json!({
        "id": id,
        "name": id,
        "context_length": 200_000,
        "max_output_tokens": 64_000,
        "supported_parameters": ["tools"],
    });
    if let (Some(target), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            target.insert(key.clone(), value.clone());
        }
    }
    base
}

fn scan_project(home: &std::path::Path, project: &std::path::Path) -> Vec<ConfigSummary> {
    relay_core::discover_in(Some(home), Some(project), None)
        .iter()
        .filter(|file| file.exists)
        .map(relay_core::scan)
        .collect()
}

fn acme_models(configs: &[ConfigSummary]) -> Vec<(String, bool)> {
    configs
        .iter()
        .flat_map(|config| config.providers.iter())
        .filter(|provider| provider.id == "acme")
        .flat_map(|provider| provider.models.iter())
        .map(|model| (model.id.clone(), model.disabled))
        .collect()
}

#[tokio::test]
async fn lifecycle_scan_marks_missing_and_discovers_candidates() {
    let tmp = tempfile::tempdir().unwrap();
    std::env::set_var("RELAY_DATA_DIR", tmp.path().join("data"));

    let mut settings = relay_core::load_settings();
    settings.lifecycle.auto_add = true;
    settings.lifecycle.auto_enable = "none".into();
    settings.lifecycle.auto_disable = false;
    settings.lifecycle.confirm_misses = 2;
    relay_core::save_settings(&settings).unwrap();

    let upstream = Upstream {
        models: Arc::new(Mutex::new(vec![
            model_json("old", json!({})),
            model_json("claude-opus-5", json!({ "family": "claude" })),
        ])),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v1/models", get(list_models))
        .with_state(upstream.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let home = tmp.path().join("home");
    let project = tmp.path().join("project");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    let config_path = project.join("opencode.jsonc");
    std::fs::write(
        &config_path,
        format!(
            r#"{{
  // 生命周期集成测试
  "model": "acme/old",
  "providers": {{
    "acme": {{
      "settings": {{ "baseURL": "http://{addr}/v1" }},
      "models": {{
        "old": {{ "name": "Old Model" }}
      }}
    }}
  }}
}}"#
        ),
    )
    .unwrap();

    // ---- 第 1 次全量扫描：old 存在；发现旗舰候选并写入配置（disabled） ----
    let configs = scan_project(&home, &project);
    assert_eq!(configs.len(), 1, "项目配置应被发现");
    let report = relay_core::availability::check(&configs).await;
    let row = report
        .providers
        .iter()
        .find(|provider| provider.provider == "acme")
        .expect("应产生 acme 的可用性行");
    assert!(row.error.is_none(), "拉取不应失败：{:?}", row.error);
    assert!(row.missing.is_empty(), "old 仍在上游列表中");

    let candidate = report
        .candidates
        .iter()
        .find(|candidate| candidate.key == "acme/claude-opus-5")
        .expect("新模型应进入候选池");
    assert_eq!(candidate.tier, "flagship", "工具+大上下文+旗舰族名 → 旗舰候选");
    assert!(!candidate.enabled, "auto_enable=none 时候选保持禁用");

    let after_first = scan_project(&home, &project);
    let models = acme_models(&after_first);
    assert!(
        models.contains(&("claude-opus-5".to_string(), true)),
        "候选应已自动写入配置且 disabled：{models:?}"
    );
    assert!(models.contains(&("old".to_string(), false)));

    // ---- 第 2 次扫描：上游下掉 old ----
    upstream
        .models
        .lock()
        .unwrap()
        .retain(|model| model["id"] != "old");
    let report = relay_core::availability::check(&after_first).await;
    let row = report
        .providers
        .iter()
        .find(|provider| provider.provider == "acme")
        .expect("acme 行");
    let missing = row
        .missing
        .iter()
        .find(|model| model.model == "old")
        .expect("old 应被标为缺失");
    assert_eq!(missing.reason, "endpoint");
    assert_eq!(missing.lifecycle, "suspect", "第一次缺失只到 suspect");
    assert_eq!(missing.confirmations, 1);
    assert_eq!(missing.severity, "P0", "默认模型属于链路基座");

    let after_second = scan_project(&home, &project);
    let models = acme_models(&after_second);
    assert!(
        models.contains(&("old".to_string(), false)),
        "auto_disable 关闭时不得改动配置：{models:?}"
    );
    let old_cfg = after_second
        .iter()
        .flat_map(|config| config.providers.iter())
        .filter(|provider| provider.id == "acme")
        .flat_map(|provider| provider.models.iter())
        .find(|model| model.id == "old")
        .unwrap();
    assert_eq!(
        old_cfg.relay.as_ref().map(|relay| relay.delisted),
        Some(true),
        "端点缺失的下架标记应同步写入配置文件"
    );

    // ---- 第 3 次立即重试：间隔不足 5h，不累计确认次数 ----
    let report = relay_core::availability::check(&after_second).await;
    let row = report
        .providers
        .iter()
        .find(|provider| provider.provider == "acme")
        .expect("acme 行");
    let missing = row
        .missing
        .iter()
        .find(|model| model.model == "old")
        .expect("old 仍缺失");
    assert_eq!(
        missing.confirmations, 1,
        "两次确认必须间隔 ≥5h，防止手动连点误判下架"
    );
    assert_eq!(missing.lifecycle, "suspect");

    // ---- 事件日志记录了生命周期推进 ----
    let events = relay_core::lifecycle::load_events();
    assert!(
        events
            .iter()
            .any(|event| event.key == "acme/old" && event.to == "suspect"),
        "应记录 available→suspect 事件：{events:?}"
    );

    // 候选跨扫描保留，不会丢 tier。
    let kept = report
        .candidates
        .iter()
        .find(|candidate| candidate.key == "acme/claude-opus-5")
        .expect("候选池跨扫描保留");
    assert_eq!(kept.tier, "flagship");
    assert!(!kept.enabled);

    // ---- 开启 auto_disable 并把上次确认时间拨回 7 小时前（模拟到点） ----
    settings.lifecycle.auto_disable = true;
    relay_core::save_settings(&settings).unwrap();
    {
        let mut catalog = relay_core::load_catalog();
        let old = catalog
            .models
            .iter_mut()
            .find(|model| model.key == "acme/old")
            .unwrap();
        assert_eq!(old.confirmations, 1);
        old.last_checked = Some(relay_core::store::now_secs() - 7 * 3600);
        relay_core::save_catalog(&catalog).unwrap();
    }
    let configs = scan_project(&home, &project);
    let report = relay_core::availability::check(&configs).await;
    let missing = report
        .providers
        .iter()
        .find(|provider| provider.provider == "acme")
        .and_then(|provider| provider.missing.iter().find(|model| model.model == "old"))
        .expect("old 应在报告中");
    assert_eq!(missing.confirmations, 2, "间隔 ≥5h 的第二次确认应累计");
    assert_eq!(missing.lifecycle, "delisted");
    assert_eq!(
        missing.severity, "P0",
        "自动禁用不应把 P0 降级成 P2（否则通知会被吞掉）"
    );
    assert_eq!(report.auto_disabled, vec!["acme/old".to_string()]);
    let after_disable = scan_project(&home, &project);
    let models = acme_models(&after_disable);
    assert!(
        models.contains(&("old".to_string(), true)),
        "auto_disable 开启后应把 delisted 模型写回为 disabled：{models:?}"
    );
    let events = relay_core::lifecycle::load_events();
    assert!(
        events
            .iter()
            .any(|event| event.key == "acme/old" && event.to == "delisted"),
        "应记录 suspect→delisted 事件"
    );

    server.abort();
    // 给 mock server 一点退出时间，避免误报端口占用（无实际必要性）。
    tokio::time::sleep(Duration::from_millis(10)).await;

    // 兜底类型检查：ModelInfo 的默认构造仍可用于既有调用方。
    let info = ModelInfo::default();
    assert!(info.id.is_empty());
}
