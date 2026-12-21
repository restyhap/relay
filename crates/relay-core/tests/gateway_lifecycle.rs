//! 网关运行时生命周期行为（真实网关 + 本地 mock 上游）：
//! - 上游 404（not_found）不重试，直接走链路下一步并写 `x-relay-served-by`；
//! - 被运行的模型在 catalog 记为 `suspect` + `runtime` 证据；
//! - 网关重启后，catalog 中 suspect/delisted 的步骤被跳过，不再请求上游。

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use relay_core::{Chain, ConfigSummary, Settings};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Default)]
struct Upstream {
    hits: Arc<Mutex<HashMap<String, usize>>>,
}

async fn chat(State(upstream): State<Upstream>, Json(body): Json<Value>) -> (axum::http::StatusCode, Json<Value>) {
    let model = body["model"].as_str().unwrap_or_default().to_string();
    *upstream.hits.lock().unwrap().entry(model.clone()).or_insert(0) += 1;
    if model == "gone" {
        return (
            axum::http::StatusCode::NOT_FOUND,
            Json(json!({
                "error": {
                    "message": "The model `gone` does not exist",
                    "type": "invalid_request_error",
                    "code": "model_not_found"
                }
            })),
        );
    }
    (
        axum::http::StatusCode::OK,
        Json(json!({
            "id": "chatcmpl-test",
            "object": "chat.completion",
            "model": model,
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "ok from backup" },
                "finish_reason": "stop"
            }]
        })),
    )
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn scan_project(home: &std::path::Path, project: &std::path::Path) -> Vec<ConfigSummary> {
    relay_core::discover_in(Some(home), Some(project), None)
        .iter()
        .filter(|file| file.exists)
        .map(relay_core::scan)
        .collect()
}

#[tokio::test]
async fn not_found_is_not_retried_marked_and_skipped_after_restart() {
    let tmp = tempfile::tempdir().unwrap();
    std::env::set_var("RELAY_DATA_DIR", tmp.path().join("data"));
    let home = tmp.path().join("home");
    let project = tmp.path().join("project");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    // 路由记录写到 $HOME/.config/relay/last-model.json，隔离到临时 home。
    std::env::set_var("HOME", &home);

    let upstream = Upstream::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v1/chat/completions", post(chat))
        .with_state(upstream.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    std::fs::write(
        project.join("opencode.jsonc"),
        format!(
            r#"{{
  "providers": {{
    "acme": {{
      "settings": {{ "baseURL": "http://{upstream_addr}/v1" }},
      "models": {{
        "gone": {{ "name": "Gone" }},
        "backup": {{ "name": "Backup" }}
      }}
    }}
  }}
}}"#
        ),
    )
    .unwrap();

    let mut settings = Settings::default();
    let gateway_port = free_port();
    settings.gateway.port = gateway_port;
    settings.gateway.allow_anonymous = true;
    settings.gateway.retry = 2;
    settings.gateway.token = "test-token".into();

    let chains = vec![Chain {
        id: "main".into(),
        name: "Main".into(),
        steps: vec!["acme/gone".into(), "acme/backup".into()],
        ..Default::default()
    }];
    let configs = scan_project(&home, &project);
    let handle = relay_core::start_gateway(&configs, &chains, "main", &settings)
        .await
        .expect("gateway should start");
    assert_eq!(handle.status().order, vec!["acme/gone", "acme/backup"]);

    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://127.0.0.1:{gateway_port}/v1/chat/completions"))
        .json(&json!({
            "model": "relay/main",
            "messages": [{ "role": "user", "content": "hi" }]
        }))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success(), "fallback 应成功");
    assert_eq!(
        response
            .headers()
            .get("x-relay-served-by")
            .and_then(|value| value.to_str().ok()),
        Some("acme/backup"),
        "响应头应标明实际服务的模型"
    );
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["choices"][0]["message"]["content"], "ok from backup");

    let hits = upstream.hits.lock().unwrap().clone();
    assert_eq!(hits.get("gone").copied().unwrap_or(0), 1, "404 不应重试");
    assert_eq!(hits.get("backup").copied().unwrap_or(0), 1);

    // 运行时证据写入 catalog：suspect + runtime，不影响在线服务。
    let catalog = relay_core::load_catalog();
    let gone = catalog
        .models
        .iter()
        .find(|model| model.key == "acme/gone")
        .expect("catalog 应有 acme/gone");
    assert_eq!(gone.lifecycle, "suspect");
    assert_eq!(gone.evidence.as_deref(), Some("runtime"));
    assert!(gone.missing_since.is_some());
    assert!(
        relay_core::availability::runtime_suspects().is_empty(),
        "刚发生的运行时 not_found 先经过 30s 去抖，不立即复核"
    );
    // 模拟 30s 过去（不真的 sleep）：把 missing_since 往前拨 60s。
    {
        let mut catalog = relay_core::load_catalog();
        let gone = catalog
            .models
            .iter_mut()
            .find(|model| model.key == "acme/gone")
            .unwrap();
        gone.missing_since = gone.missing_since.map(|since| since.saturating_sub(60));
        relay_core::save_catalog(&catalog).unwrap();
    }
    assert_eq!(
        relay_core::availability::runtime_suspects(),
        ["acme".to_string()].into_iter().collect(),
        "去抖结束后，调度器应定向复核该厂商"
    );

    // 重启网关（模拟刷新路由表）：suspect 的步骤不再进入路由。
    handle.stop().await;
    let configs = scan_project(&home, &project);
    let handle = relay_core::start_gateway(&configs, &chains, "main", &settings)
        .await
        .expect("gateway should restart");
    assert_eq!(handle.status().order, vec!["acme/backup"]);
    // 新客户端：避免复用指向已停止旧监听器的 keep-alive 连接（测试环境假象）。
    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://127.0.0.1:{gateway_port}/v1/chat/completions"))
        .json(&json!({
            "model": "relay/main",
            "messages": [{ "role": "user", "content": "hi again" }]
        }))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    assert_eq!(
        response
            .headers()
            .get("x-relay-served-by")
            .and_then(|value| value.to_str().ok()),
        Some("acme/backup")
    );
    let hits = upstream.hits.lock().unwrap().clone();
    assert_eq!(
        hits.get("gone").copied().unwrap_or(0),
        1,
        "被 catalog 标为 suspect 的步骤不应再被请求"
    );
    assert_eq!(hits.get("backup").copied().unwrap_or(0), 2);

    handle.stop().await;
    server.abort();
    tokio::time::sleep(Duration::from_millis(10)).await;
}
