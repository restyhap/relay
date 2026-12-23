//! 批量引入候选规则集成测试：免费旗舰自动激活并保留待查看标记，其余仅完成引入。

use relay_core::{CandidateTarget, Catalog};
use serde_json::Value;

fn target(root: &std::path::Path, key: &str, provider: &str, model_id: &str) -> CandidateTarget {
    CandidateTarget {
        config_path: root.join("opencode.jsonc").to_string_lossy().to_string(),
        provider: provider.to_string(),
        model_id: model_id.to_string(),
        key: key.to_string(),
    }
}

#[test]
fn batch_import_auto_activates_free_flagship_and_review_clears_highlight() {
    let tmp = tempfile::tempdir().unwrap();
    std::env::set_var("RELAY_DATA_DIR", tmp.path());
    let config_path = tmp.path().join("opencode.jsonc");
    std::fs::write(
        &config_path,
        r#"{
  "providers": {
    "acme": {
      "models": {
        "flagship-free": { "name": "Flagship Free", "disabled": true },
        "flagship-paid": { "name": "Flagship Paid", "disabled": true },
        "standard-free": { "name": "Standard Free", "disabled": true }
      }
    }
  }
}"#,
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("catalog.json"),
        r#"{
  "models": [
    { "key": "acme/flagship-free", "provider": "acme", "modelId": "flagship-free", "tier": "flagship", "costInput": 0, "costOutput": 0, "tools": true, "lifecycle": "candidate", "disabled": true },
    { "key": "acme/flagship-paid", "provider": "acme", "modelId": "flagship-paid", "tier": "flagship", "costInput": 3, "costOutput": 15, "tools": true, "lifecycle": "candidate", "disabled": true },
    { "key": "acme/standard-free", "provider": "acme", "modelId": "standard-free", "tier": "standard", "costInput": 0, "costOutput": 0, "tools": true, "lifecycle": "candidate", "disabled": true }
  ]
}"#,
    )
    .unwrap();

    std::fs::write(
        tmp.path().join("model-availability.json"),
        r#"{"candidates":[
          {"key":"acme/flagship-free","provider":"acme","modelId":"flagship-free","name":"Flagship Free","tier":"flagship","context":null,"output":null,"costInput":0,"costOutput":0,"tools":true,"firstSeen":1,"enabled":false},
          {"key":"acme/flagship-paid","provider":"acme","modelId":"flagship-paid","name":"Flagship Paid","tier":"flagship","context":null,"output":null,"costInput":3,"costOutput":15,"tools":true,"firstSeen":1,"enabled":false}
        ]}"#,
    )
    .unwrap();

    let outcome = relay_core::import_candidates(&[
        target(tmp.path(), "acme/flagship-free", "acme", "flagship-free"),
        target(tmp.path(), "acme/flagship-paid", "acme", "flagship-paid"),
        target(tmp.path(), "acme/standard-free", "acme", "standard-free"),
    ])
    .unwrap();
    assert_eq!(outcome.imported_keys.len(), 3);
    assert_eq!(
        outcome.auto_activated_keys,
        vec!["acme/flagship-free".to_string()]
    );

    let text = std::fs::read_to_string(&config_path).unwrap();
    let root: Value = jsonc_parser::parse_to_serde_value(&text, &Default::default()).unwrap();
    assert_ne!(
        root.pointer("/providers/acme/models/flagship-free/disabled"),
        Some(&Value::Bool(true)),
        "免费旗舰应自动激活"
    );
    assert_eq!(
        root.pointer("/providers/acme/models/flagship-paid/disabled"),
        Some(&Value::Bool(true)),
        "付费旗舰仅引入不启用"
    );
    assert_eq!(
        root.pointer("/providers/acme/models/standard-free/disabled"),
        Some(&Value::Bool(true)),
        "非旗舰仅引入不启用"
    );

    let catalog: Catalog =
        serde_json::from_str(&std::fs::read_to_string(tmp.path().join("catalog.json")).unwrap())
            .unwrap();
    let free = catalog
        .models
        .iter()
        .find(|model| model.key == "acme/flagship-free")
        .unwrap();
    assert_eq!(free.lifecycle, "candidate");
    assert!(!free.disabled);
    let root_after: Value =
        jsonc_parser::parse_to_serde_value(&std::fs::read_to_string(&config_path).unwrap(), &Default::default())
            .unwrap();
    assert_eq!(
        root_after.pointer("/providers/acme/models/flagship-free/__relay/autoImported"),
        Some(&Value::Bool(true))
    );
    let paid = catalog
        .models
        .iter()
        .find(|model| model.key == "acme/flagship-paid")
        .unwrap();
    assert_eq!(paid.lifecycle, "available");

    let report: Value = serde_json::from_str(
        &std::fs::read_to_string(tmp.path().join("model-availability.json")).unwrap(),
    )
    .unwrap();
    let rows = report["candidates"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["key"], "acme/flagship-free");
    assert_eq!(rows[0]["enabled"], true);
    assert_eq!(rows[0]["autoImported"], true);

    assert!(relay_core::review_candidate(&config_path, "acme/flagship-free").unwrap());
    assert!(!relay_core::review_candidate(&config_path, "acme/flagship-free").unwrap());
    let catalog: Catalog =
        serde_json::from_str(&std::fs::read_to_string(tmp.path().join("catalog.json")).unwrap())
            .unwrap();
    let reviewed = catalog
        .models
        .iter()
        .find(|model| model.key == "acme/flagship-free")
        .unwrap();
    assert_eq!(reviewed.lifecycle, "candidate");
    let root_reviewed: Value =
        jsonc_parser::parse_to_serde_value(&std::fs::read_to_string(&config_path).unwrap(), &Default::default())
            .unwrap();
    assert!(
        root_reviewed
            .pointer("/providers/acme/models/flagship-free/__relay/autoImported")
            .is_none(),
        "点击查看后应与普通已启用一致"
    );
    let report: Value = serde_json::from_str(
        &std::fs::read_to_string(tmp.path().join("model-availability.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(report["candidates"][0]["autoImported"], false);
}
