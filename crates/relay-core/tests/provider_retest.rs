//! 端到端验证厂商模型检测：`/models` 为唯一结果，同步配置并写入 __relay 状态。

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use relay_core::ProviderRetestEvent;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone)]
struct Upstream {
    models: Arc<Mutex<Vec<Value>>>,
}

async fn list_models(State(upstream): State<Upstream>) -> Json<Value> {
    Json(json!({ "data": upstream.models.lock().unwrap().clone() }))
}

#[tokio::test]
async fn model_check_syncs_models_and_reports_new_old_and_downlisted() {
    let tmp = tempfile::tempdir().unwrap();
    std::env::set_var("RELAY_DATA_DIR", tmp.path().join("data"));
    let models = Arc::new(Mutex::new(vec![
        json!({"id":"good","name":"Good","pricing":{"prompt":0,"completion":0}}),
        json!({"id":"legacy","name":"Legacy"}),
        json!({"id":"off","name":"Off"}),
        json!({"id":"new-model","name":"New Model"}),
    ]));
    let upstream = Upstream { models: models.clone() };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v1/models", get(list_models))
        .with_state(upstream);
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
  "providers": {{
    "acme": {{
      "settings": {{ "baseURL": "http://{addr}/v1" }},
      "models": {{
        "good": {{ "name": "Good" }},
        "legacy": {{ "name": "Legacy" }},
        "ghost": {{ "name": "Ghost" }},
        "off": {{ "name": "Off", "disabled": true }}
      }}
    }}
  }}
}}"#
        ),
    )
    .unwrap();

    let events = Arc::new(Mutex::new(Vec::<ProviderRetestEvent>::new()));
    let sink_events = events.clone();
    let sink: relay_core::RetestSink = Arc::new(move |event| sink_events.lock().unwrap().push(event));
    let report = relay_core::run_provider_retest(&config_path, "acme", sink)
        .await
        .unwrap();
    assert!(report.models_ok);
    assert_eq!(report.models_count, Some(4));
    assert_eq!(report.new_models, vec!["new-model".to_string()]);
    assert_eq!(report.kept_models, 3);
    assert_eq!(report.delisted_models, vec!["ghost".to_string()]);
    assert!(report.recovered_models.is_empty());
    assert!(report.models_synced);
    assert_eq!(report.added_models, 1);
    assert_eq!(report.total, 5);
    assert_eq!(report.tested, 3, "已启用与新增模型应发起真实连通性测试");
    assert_eq!(report.free_models, vec!["good".to_string()]);

    let scanned = relay_core::scan(&relay_core::discover_in(Some(&home), Some(&project), None)[0]);
    let provider = scanned
        .providers
        .iter()
        .find(|provider| provider.id == "acme")
        .unwrap();
    let by_id = |id: &str| provider.models.iter().find(|model| model.id == id).unwrap();
    assert!(by_id("new-model").disabled, "新模型默认禁用");
    assert_eq!(
        by_id("good").cost_input,
        Some(0.0),
        "共享收费判定函数应把免费模型写回配置"
    );
    assert!(by_id("new-model").relay.as_ref().unwrap().new_model);
    assert!(by_id("ghost").relay.as_ref().unwrap().delisted);
    assert!(!by_id("good").relay.as_ref().is_some_and(|relay| relay.delisted));
    assert!(!by_id("good").relay.as_ref().is_some_and(|relay| relay.new_model));

    // 第二次：ghost 恢复；legacy 下架；new-model 成为已有模型。
    *models.lock().unwrap() = vec![
        json!({"id":"good","name":"Good","pricing":{"prompt":0,"completion":0}}),
        json!({"id":"ghost","name":"Ghost"}),
        json!({"id":"off","name":"Off"}),
        json!({"id":"new-model","name":"New Model"}),
    ];
    let guard = relay_core::probe_guard::acquire(&config_path, "acme").await;
    let queued_events = Arc::new(Mutex::new(Vec::<ProviderRetestEvent>::new()));
    let qe = queued_events.clone();
    let queued_sink: relay_core::RetestSink = Arc::new(move |event| qe.lock().unwrap().push(event));
    let path_for_task = config_path.clone();
    let handle = tokio::spawn(async move {
        relay_core::run_provider_retest(&path_for_task, "acme", queued_sink).await
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if queued_events.lock().unwrap().iter().any(|event| event.phase == "queued") {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "应排队等待厂商保护许可");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    drop(guard);
    let second = handle.await.unwrap().unwrap();
    assert!(second.waited_for_guard);
    assert!(second.new_models.is_empty());
    assert_eq!(second.delisted_models, vec!["legacy".to_string()]);
    assert_eq!(second.recovered_models, vec!["ghost".to_string()]);
    assert_eq!(second.kept_models, 4);

    server.abort();
    tokio::time::sleep(Duration::from_millis(10)).await;
}
