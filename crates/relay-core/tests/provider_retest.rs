//! 端到端验证厂商真实可用性测试：真实 HTTP 调用、临时错误重试、结果持久化、
//! 配置同步以及厂商级保护串行（其它后台任务占用时排队等待）。

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use relay_core::ProviderRetestEvent;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone)]
struct MockState {
    flaky: Arc<AtomicUsize>,
}

async fn list_models() -> Json<Value> {
    Json(json!({
        "data": [
            { "id": "good" },
            { "id": "bad" },
            { "id": "flaky" },
            { "id": "new-model" }
        ]
    }))
}

async fn chat(
    State(state): State<MockState>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let model = body.get("model").and_then(Value::as_str).unwrap_or("");
    let ok = || {
        (
            StatusCode::OK,
            Json(json!({
                "choices": [{ "message": { "role": "assistant", "content": "OK" } }]
            })),
        )
    };
    match model {
        "good" | "new-model" | "pre-candidate" => ok(),
        "flaky" => {
            if state.flaky.fetch_add(1, Ordering::SeqCst) == 0 {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "error": { "message": "overloaded, try again" } })),
                )
            } else {
                ok()
            }
        }
        _ => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": { "message": "model not found" } })),
        ),
    }
}

fn find_check<'a>(
    report: &'a relay_core::ProviderRetestReport,
    model: &str,
) -> &'a relay_core::ModelRetestCheck {
    report
        .models
        .iter()
        .find(|check| check.model == model)
        .unwrap_or_else(|| panic!("报告里缺少模型 {model}"))
}

#[tokio::test]
async fn retest_checks_real_use_retries_and_waits_for_other_probes() {
    let tmp = tempfile::tempdir().unwrap();
    std::env::set_var("RELAY_DATA_DIR", tmp.path().join("data"));

    let state = MockState {
        flaky: Arc::new(AtomicUsize::new(0)),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v1/models", get(list_models))
        .route("/v1/chat/completions", post(chat))
        .with_state(state);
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
  // 真实可用性测试集成用例
  "providers": {{
    "acme": {{
      "settings": {{ "baseURL": "http://{addr}/v1" }},
      "models": {{
        "good": {{ "name": "Good" }},
        "bad": {{ "name": "Bad" }},
        "flaky": {{ "name": "Flaky" }},
        "pre-candidate": {{ "name": "Pre Candidate", "disabled": true }},
        "off": {{ "name": "Off", "disabled": true }}
      }}
    }}
  }}
}}"#
        ),
    )
    .unwrap();
    std::fs::create_dir_all(tmp.path().join("data")).unwrap();
    std::fs::write(
        tmp.path().join("data").join("catalog.json"),
        r#"{"models":[{"key":"acme/pre-candidate","provider":"acme","modelId":"pre-candidate","lifecycle":"candidate"}]}"#,
    )
    .unwrap();

    let events = Arc::new(Mutex::new(Vec::<ProviderRetestEvent>::new()));
    let events_for_sink = events.clone();
    let sink: relay_core::RetestSink = Arc::new(move |event| {
        events_for_sink.lock().unwrap().push(event);
    });
    let report = relay_core::run_provider_retest(&config_path, "acme", sink)
        .await
        .unwrap();

    assert_eq!(
        report.total, 5,
        "已启用模型、/models 新增模型及已同步为候选的新模型都要真实调用"
    );
    assert_eq!(report.skipped_disabled, 1);
    assert_eq!(report.usable, 4);
    assert_eq!(report.unusable, 1);
    assert_eq!(report.inconclusive, 0);
    assert!(report.models_ok);
    assert_eq!(report.models_count, Some(4));
    assert!(report.models_error.is_none());
    assert!(report.models_synced);
    assert_eq!(report.added_models, 1, "同步发现的新模型");
    assert!(report.sync_error.is_none());
    assert!(!report.waited_for_guard);

    let good = find_check(&report, "good");
    assert_eq!(good.status, "usable");
    assert_eq!(good.listed, Some(true));
    assert_eq!(good.attempts, 1);
    let bad = find_check(&report, "bad");
    assert_eq!(bad.status, "unusable");
    assert_eq!(bad.http_status, Some(404));
    assert_eq!(bad.listed, Some(true));
    let flaky = find_check(&report, "flaky");
    assert_eq!(flaky.status, "usable", "503 重试后成功应判为可用");
    assert_eq!(flaky.attempts, 2, "临时错误应自动重试");
    let new_model = find_check(&report, "new-model");
    assert_eq!(new_model.status, "usable");
    assert_eq!(new_model.origin, "new");
    assert_eq!(new_model.listed, Some(true));
    let pre_candidate = find_check(&report, "pre-candidate");
    assert_eq!(pre_candidate.status, "usable");
    assert_eq!(pre_candidate.origin, "new");
    assert_eq!(pre_candidate.listed, Some(false));
    assert!(
        report.models.iter().all(|check| check.model != "off"),
        "禁用模型不应参与真实调用"
    );

    // 结果已持久化，界面重新打开时可恢复。
    let loaded = relay_core::load_provider_retest(&config_path, "acme").expect("应读到持久化报告");
    assert_eq!(loaded.usable, 4);
    assert_eq!(loaded.checked_at, report.checked_at);
    assert_eq!(find_check(&loaded, "new-model").origin, "new");
    let catalog = relay_core::catalog::load_catalog();
    let pre_candidate = catalog
        .models
        .iter()
        .find(|model| model.key == "acme/pre-candidate")
        .expect("catalog 应保留未列出的模型");
    assert_eq!(pre_candidate.lifecycle, "suspect", "/models 未列出需同步为下架待确认");
    let listed = catalog
        .models
        .iter()
        .find(|model| model.key == "acme/good")
        .expect("catalog 应包含正常模型");
    assert_eq!(listed.lifecycle, "available");

    // 新模型同步回配置且默认禁用，不改变已有启用选择。
    let scanned: Vec<_> = relay_core::discover_in(Some(&home), Some(&project), None)
        .iter()
        .filter(|file| file.exists)
        .map(relay_core::scan)
        .collect();
    let provider = scanned[0]
        .providers
        .iter()
        .find(|provider| provider.id == "acme")
        .unwrap();
    let new_model = provider
        .models
        .iter()
        .find(|model| model.id == "new-model")
        .expect("新模型应写入配置");
    assert!(new_model.disabled, "新模型默认禁用");
    assert!(
        provider
            .models
            .iter()
            .any(|model| model.id == "off" && model.disabled)
    );

    // 保护机制：其它后台探测占用同一厂商时，新测试必须排队等待，而不是并发请求。
    let first_events = events.lock().unwrap().len();
    {
        let seen = events.lock().unwrap();
        assert!(seen[..first_events]
            .iter()
            .any(|event| event.phase == "finished" && event.finished));
        assert!(seen[..first_events]
            .iter()
            .any(|event| event.check.as_ref().is_some_and(|check| check.model == "new-model" && check.origin == "new")));
    }

    let guard = relay_core::probe_guard::acquire(&config_path, "acme").await;
    let queued_events = Arc::new(Mutex::new(Vec::<ProviderRetestEvent>::new()));
    let queued_for_sink = queued_events.clone();
    let queued_sink: relay_core::RetestSink = Arc::new(move |event| {
        queued_for_sink.lock().unwrap().push(event);
    });
    let path_for_task = config_path.clone();
    let handle = tokio::spawn(async move {
        relay_core::run_provider_retest(&path_for_task, "acme", queued_sink).await
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let seen = queued_events.lock().unwrap();
        if seen.iter().any(|event| event.phase == "queued") {
            assert!(
                !seen.iter().any(|event| event.finished),
                "持有保护许可期间不得开始真实调用"
            );
            break;
        }
        drop(seen);
        assert!(
            tokio::time::Instant::now() < deadline,
            "被保护许可挡住时应先上报排队状态"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    drop(guard);
    let second = handle.await.unwrap().unwrap();
    assert!(second.waited_for_guard);
    assert_eq!(second.skipped_disabled, 3);
    assert_eq!(second.usable, 2);
    assert_eq!(second.unusable, 1);
    assert_eq!(second.inconclusive, 0);
    {
        let seen = queued_events.lock().unwrap();
        assert!(seen.iter().any(|event| event.phase == "finished"));
    }

    server.abort();
    tokio::time::sleep(Duration::from_millis(10)).await;
}
