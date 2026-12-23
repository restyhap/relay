use relay_core::{
    app_paths, apply_write, catalog_from_configs, delete_pipeline, discover, export_litellm,
    export_policy_json, import_legacy, list_snapshots, load_catalog, load_pipelines,
    load_scorebook, load_settings, presets, preview_write, recommend, restore_snapshot,
    save_catalog, save_settings, scan, score_catalog, scorebook_summary, set_active_pipeline,
    sync_provider, upsert_pipeline, AppPaths, Catalog, Chain, ChainStore, ConfigSummary,
    EnvironmentReport, ExportResult, GatewayStatus, ImportReport, InstallResult, Pipeline,
    PipelineStore, Preset, ProbeResult, Recommendation, SchemaReport, ScoredModel, Settings,
    SnapshotMeta, SyncOutcome, WritePreview, WriteResult,
};
use std::path::{Path, PathBuf};
use std::sync::{atomic::AtomicBool, Arc, Mutex};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, WindowEvent};
use tauri_plugin_autostart::MacosLauncher;
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_notification::NotificationExt;

fn show_main(app: &tauri::AppHandle) {
    #[cfg(target_os = "macos")]
    {
        let _ = app.set_activation_policy(tauri::ActivationPolicy::Regular);
    }
    if let Some(window) = app.get_webview_window("main") {
        clamp_window_to_monitor(&window);
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        schedule_geometry_recheck(app.clone());
    }
}

/// Keep the window usable after monitor changes or the window-state plugin's
/// known macOS bug (it restores physical pixels as if they were logical points,
/// so a Retina window comes back 2x too big and mostly off-screen -> blank
/// window). If the restored geometry does not fit the work area we first try
/// undoing the 2x mistake, then clamp, then re-center.
fn clamp_window_to_monitor(window: &tauri::WebviewWindow) -> bool {
    let monitor = window
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| window.primary_monitor().ok().flatten());
    // `current_monitor()` is None for a window that is entirely off-screen,
    // which is exactly the case that needs fixing.
    let Some(monitor) = monitor else {
        return false;
    };
    let scale = window
        .scale_factor()
        .unwrap_or_else(|_| monitor.scale_factor())
        .max(0.1);
    let area_pos = monitor
        .work_area()
        .position
        .to_logical::<f64>(monitor.scale_factor());
    let area_size = monitor
        .work_area()
        .size
        .to_logical::<f64>(monitor.scale_factor());
    let Ok(inner) = window.inner_size() else {
        return false;
    };
    let mut width = inner.to_logical::<f64>(scale).width;
    let mut height = inner.to_logical::<f64>(scale).height;
    let Ok(outer) = window.outer_position() else {
        return false;
    };
    let pos = outer.to_logical::<f64>(scale);

    let fits = width <= area_size.width && height <= area_size.height;
    let visible = pos.x + 80.0 >= area_pos.x
        && pos.y + 40.0 >= area_pos.y
        && pos.x <= area_pos.x + area_size.width - 80.0
        && pos.y <= area_pos.y + area_size.height - 40.0;
    if fits && visible {
        return false;
    }

    if !fits {
        let halved_fits = scale > 1.0
            && width / scale <= area_size.width + 1.0
            && height / scale <= area_size.height + 1.0;
        if halved_fits {
            width /= scale;
            height /= scale;
        } else {
            width = width.min(area_size.width);
            height = height.min(area_size.height);
        }
    }
    width = width.max(920.0).min(area_size.width);
    height = height.max(620.0).min(area_size.height);

    let _ = window.set_size(tauri::LogicalSize::new(width, height));
    if !visible || !fits {
        let _ = window.center();
    }
    eprintln!("relay: window geometry clamped to {width:.0}x{height:.0}");
    true
}

/// Re-check once after startup: the window-state plugin can apply the saved
/// geometry slightly after `setup`, so a single check is not enough.
fn schedule_geometry_recheck(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        if let Some(window) = app.get_webview_window("main") {
            clamp_window_to_monitor(&window);
        }
    });
}

#[tauri::command]
fn scan_configs(project_dir: Option<String>) -> Vec<ConfigSummary> {
    let project = project_dir.map(PathBuf::from);
    let vault_ids: std::collections::HashSet<String> = relay_core::vault::ids()
        .unwrap_or_default()
        .into_iter()
        .collect();
    discover(project)
        .iter()
        .map(|file| {
            let mut summary = scan(file);
            relay_core::scan::apply_vault_keys(&mut summary, &vault_ids);
            summary
        })
        .collect()
}

// ---------- model availability ----------

/// 生命周期扫描后的统一收尾：事件广播、系统通知、托盘提示、自动禁用后的
/// 网关刷新。手动检查命令与后台调度器共用。
///
/// 通知分级（用户可在设置关闭系统通知）：
/// - P0（默认模型 / 链路首步 / 单步链路）：系统通知；状态升级（suspect→
///   delisted）会再次通知，同一状态只提醒一次；
/// - P1（链路中间步骤）：只走 `lifecycle-changed` 应用内横幅 / 摘要，不弹系统通知；
/// - P2（不在任何链路）：只在模型页展示，不通知。
/// 新发现的编程旗舰候选：即时系统通知一次，其余候选只进候选池。
async fn after_lifecycle_scan(
    app: &tauri::AppHandle,
    report: &relay_core::availability::AvailabilityReport,
) {
    let _ = app.emit("lifecycle-changed", report);
    let settings = load_settings();
    let now = relay_core::store::now_secs();
    if settings.notifications {
        for provider in &report.providers {
            for item in &provider.missing {
                if item.severity != "P0" {
                    continue;
                }
                let key = format!("{}/{}", provider.provider, item.model);
                if !relay_core::lifecycle::claim_notice(&key, &item.lifecycle, now) {
                    continue;
                }
                let state_label = if item.lifecycle == "delisted" {
                    "已下架"
                } else {
                    "疑似不可用"
                };
                let replacement = item
                    .replacement
                    .as_deref()
                    .map(|replacement| format!("；疑似继任/改名：{replacement}"))
                    .unwrap_or_default();
                let body = format!(
                    "{state_label}（来源 {}，已确认 {}/{}）{replacement}。请到「概览」查看建议或一键禁用。",
                    item.reason,
                    item.confirmations,
                    settings.lifecycle.confirm_misses.max(1)
                );
                let _ = app
                    .notification()
                    .builder()
                    .title(format!("Relay：{key} 可能已不可用"))
                    .body(body)
                    .show();
            }
        }
        if let Some(checked_at) = report.checked_at {
            for candidate in &report.candidates {
                if candidate.tier != "flagship" || candidate.first_seen != Some(checked_at) {
                    continue;
                }
                if !relay_core::lifecycle::claim_notice(&candidate.key, "candidate", now) {
                    continue;
                }
                let _ = app
                    .notification()
                    .builder()
                    .title(format!(
                        "Relay：发现新的编程旗舰候选 {}",
                        candidate.model_id
                    ))
                    .body("已自动写入配置并保持禁用，可在「概览 → 新模型候选」查看后启用。")
                    .show();
            }
        }
    }
    if let Some(tray) = app.tray_by_id("main") {
        let total = report.missing_total();
        if total == 0 {
            let _ = tray.set_tooltip(None::<&str>);
        } else {
            let tip = format!("Relay：{total} 个已启用模型异常，点击查看");
            let _ = tray.set_tooltip(Some(tip.as_str()));
        }
    }
    // 模型进入 suspect/delisted 后网关应跳过它；或自动禁用写回后需要重启网关
    // 重新加载路由表。无异常时不重启。
    let has_blocked = report.providers.iter().any(|provider| {
        provider
            .missing
            .iter()
            .any(|model| model.lifecycle == "delisted" || model.lifecycle == "suspect")
    });
    if !report.recovered.is_empty() || has_blocked {
        // 只重启已在运行的网关：扫描不应把用户手动停掉的网关重新拉起。
        let running = app
            .state::<GatewayState>()
            .0
            .lock()
            .map(|guard| guard.is_some())
            .unwrap_or(false);
        if running {
            if let Err(err) = refresh_gateway(app.clone()).await {
                eprintln!("relay: 生命周期变化后刷新网关失败：{err}");
            }
        }
    }
}

/// 后台生命周期调度：每 60s 处理一次运行时 not_found 线索（去抖后定向复核），
/// 每隔 `lifecycle.scanIntervalHours`（默认 6h）做一次全量扫描。启动首扫由
/// 前端挂载时触发；若 5 分钟内没有结果，调度器在首个 tick 自行补扫。
fn spawn_lifecycle_scheduler(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(20)).await;
        let now = relay_core::store::now_secs();
        let cached = relay_core::availability::load_report().checked_at;
        let mut last_full_scan = cached
            .filter(|checked_at| now.saturating_sub(*checked_at) < 5 * 60)
            .unwrap_or(0);
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(60));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            let settings = load_settings();
            if !settings.lifecycle.scan_enabled {
                continue;
            }
            let now = relay_core::store::now_secs();

            // 1) 运行时 not_found：只复核涉及的厂商，避免全量网络请求。
            let suspects = relay_core::availability::runtime_suspects();
            if !suspects.is_empty() {
                let configs = scan_configs(settings.project_dir.clone());
                if !configs.is_empty() {
                    let report = relay_core::availability::check_providers(&configs, &suspects).await;
                    after_lifecycle_scan(&app, &report).await;
                }
            }

            // 2) 周期全量扫描（含新模型候选发现）。
            let interval = settings
                .lifecycle
                .scan_interval_hours
                .max(1)
                .saturating_mul(3600);
            if now.saturating_sub(last_full_scan) >= interval {
                let configs = scan_configs(settings.project_dir.clone());
                if !configs.is_empty() {
                    let report = relay_core::availability::check(&configs).await;
                    after_lifecycle_scan(&app, &report).await;
                }
                last_full_scan = relay_core::store::now_secs();
            }
        }
    });
}

/// 应用启动时确认配置里启用的模型仍在厂商目录中。
///
/// 结果写入应用数据目录，前端先读缓存，再在启动时立即后台重跑。
#[tauri::command]
async fn check_model_availability(
    app: tauri::AppHandle,
    project_dir: Option<String>,
) -> relay_core::availability::AvailabilityReport {
    let project = project_dir.or_else(|| load_settings().project_dir);
    let configs: Vec<ConfigSummary> = scan_configs(project);
    let report = relay_core::availability::check(&configs).await;
    after_lifecycle_scan(&app, &report).await;
    report
}

#[tauri::command]
fn model_availability() -> relay_core::availability::AvailabilityReport {
    relay_core::availability::load_report()
}

#[tauri::command]
fn app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[tauri::command]
fn list_presets() -> Vec<Preset> {
    presets()
}

#[tauri::command]
fn save_custom_preset(preset: Preset) -> Result<Vec<Preset>, String> {
    relay_core::save_custom_preset(preset)?;
    Ok(presets())
}

#[tauri::command]
fn delete_custom_preset(id: String) -> Result<Vec<Preset>, String> {
    relay_core::delete_custom_preset(&id)?;
    Ok(presets())
}

#[tauri::command]
async fn probe_provider(
    config_path: String,
    provider_id: String,
    mode: String,
    model: Option<String>,
) -> ProbeResult {
    let mut result = relay_core::probe_provider(
        Path::new(&config_path),
        &provider_id,
        &mode,
        model.as_deref(),
    )
    .await;
    if mode == "models" && result.ok && !result.model_details.is_empty() {
        match relay_core::apply_models(Path::new(&config_path), &provider_id, &result.model_details)
        {
            Ok(added) => {
                let _ = relay_core::merge_models(&provider_id, &result.model_details);
                relay_core::canonicalize_model_infos(&provider_id, &mut result.model_details);
                result.models = result
                    .model_details
                    .iter()
                    .map(|model| model.id.clone())
                    .collect();
                result.model_count = Some(result.models.len());
                result.sample = result.models.iter().take(12).cloned().collect();
                result.message = Some(if added > 0 {
                    format!("已写入 {added} 个模型到配置")
                } else {
                    "模型已是最新".to_string()
                });
            }
            Err(err) => {
                result.message = Some(format!("测试成功，但写入配置失败：{err}"));
            }
        }
    }
    relay_core::probe_cache::save(&config_path, &provider_id, &mode, &result);
    // A real chat probe is authoritative availability data — feed it into the
    // scorebook so the ranking's status column stops showing "unknown".
    if mode == "chat" {
        let note = if result.ok {
            Some("连通性探测通过".to_string())
        } else {
            Some("连通性探测失败".to_string())
        };
        let _ = relay_core::record_provider_status(&provider_id, result.ok, note);
    }
    result
}

#[tauri::command]
fn cached_probe(
    config_path: String,
    provider_id: String,
    mode: String,
) -> Option<relay_core::CachedProbe> {
    relay_core::probe_cache::load(&config_path, &provider_id, &mode)
}

#[tauri::command]
fn clear_probe_cache(config_path: String, provider_id: String) {
    relay_core::probe_cache::clear(&config_path, &provider_id);
}

#[tauri::command]
async fn probe_draft(
    base_url: String,
    auth_style: String,
    model: Option<String>,
    api_key: Option<String>,
    env_ref: Option<String>,
    mode: String,
) -> ProbeResult {
    relay_core::probe_draft(
        &base_url,
        &auth_style,
        model.as_deref(),
        api_key.as_deref(),
        env_ref.as_deref(),
        &mode,
    )
    .await
}

#[tauri::command]
async fn save_provider_secret(
    app: tauri::AppHandle,
    provider_id: String,
    secret: String,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || relay_core::save_secret(&provider_id, &secret))
        .await
        .map_err(|err| err.to_string())??;
    // Hot key resolution already applies the key on the next request; rebuild
    // the routes in the background (a synchronous restart used to hang the UI
    // while in-flight chat streams were still open).
    tauri::async_runtime::spawn(async move {
        if let Err(err) = refresh_gateway(app).await {
            eprintln!("relay: gateway refresh after key save failed: {err}");
        }
    });
    Ok(())
}

#[tauri::command]
async fn delete_provider_secret(app: tauri::AppHandle, provider_id: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || relay_core::delete_secret(&provider_id))
        .await
        .map_err(|err| err.to_string())??;
    tauri::async_runtime::spawn(async move {
        if let Err(err) = refresh_gateway(app).await {
            eprintln!("relay: gateway refresh after key delete failed: {err}");
        }
    });
    Ok(())
}

#[tauri::command]
fn vault_info() -> relay_core::VaultInfo {
    relay_core::vault_info()
}

#[tauri::command]
fn vault_ids() -> Result<Vec<String>, String> {
    relay_core::vault::ids()
}

#[tauri::command]
async fn secret_status(provider_id: String) -> bool {
    tauri::async_runtime::spawn_blocking(move || relay_core::secret_exists(&provider_id))
        .await
        .unwrap_or(false)
}

#[tauri::command]
async fn export_secret_to_file(provider_id: String, path: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        relay_core::export_secret(&provider_id, Path::new(&path))
            .map(|path| path.to_string_lossy().to_string())
    })
    .await
    .map_err(|err| err.to_string())?
}

#[tauri::command]
async fn preview_config_import(
    source_path: String,
    target_path: String,
) -> Result<relay_core::ConfigImportAssessment, String> {
    let preview =
        relay_core::preview_config_import(Path::new(&source_path), Path::new(&target_path))?;
    let schema_report = relay_core::validate_config(Path::new(&source_path)).await;
    Ok(relay_core::ConfigImportAssessment {
        preview,
        schema_report,
    })
}

#[tauri::command]
async fn apply_config_import(
    source_path: String,
    target_path: String,
    expected_source_hash: String,
    expected_target_hash: String,
) -> Result<relay_core::ConfigImportResult, String> {
    let schema_report = relay_core::validate_config(Path::new(&source_path)).await;
    if schema_report.source != "none" && !schema_report.ok {
        let details = schema_report
            .errors
            .iter()
            .take(5)
            .map(|issue| {
                if issue.path.is_empty() {
                    issue.message.clone()
                } else {
                    format!("{}: {}", issue.path, issue.message)
                }
            })
            .collect::<Vec<_>>()
            .join("；");
        return Err(format!("源配置未通过 OpenCode schema 校验：{details}"));
    }
    relay_core::apply_config_import(
        Path::new(&source_path),
        Path::new(&target_path),
        &expected_source_hash,
        &expected_target_hash,
    )
}

#[tauri::command]
fn export_config_redacted(
    source_path: String,
    output_path: String,
) -> Result<relay_core::ConfigExportResult, String> {
    relay_core::export_config_redacted(Path::new(&source_path), Path::new(&output_path))
}

#[tauri::command]
async fn verify_free_models(
    config_path: String,
    provider_id: String,
) -> Result<relay_core::FreeModelReport, String> {
    relay_core::verify_free_models(Path::new(&config_path), &provider_id).await
}

// ---------- scoring workbench (weights / anchors / question bank) ----------

// ---------- task-based evaluation (replaces the keyword leaderboard) ----------

/// The effective question bank plus a shape summary for the UI. Async so the
/// one-time bank parse never blocks the webview's main thread.
#[tauri::command]
async fn get_eval_bank() -> serde_json::Value {
    let bank = relay_core::eval::bank::load_bank();
    let summary = relay_core::eval::bank::bank_summary(&bank);
    serde_json::json!({
        "summary": summary,
        "categories": relay_core::eval::model::CATEGORIES,
        "judgeTypes": bank.cases.iter().map(|case| case.judge_type.clone()).collect::<std::collections::BTreeSet<_>>(),
    })
}

/// Import a bank from disk; validates before it replaces the current one.
#[tauri::command]
fn import_eval_bank(path: String) -> Result<serde_json::Value, String> {
    let bank_result = relay_core::eval::bank::import_bank(Path::new(&path));
    let bank = bank_result?;
    Ok(serde_json::json!(relay_core::eval::bank::bank_summary(&bank)))
}

/// Past runs, newest first. Async: serializing the stored cases can grow with
/// the 50-run history and must not block the main thread.
#[tauri::command]
async fn list_eval_runs() -> Vec<relay_core::eval::model::EvalRun> {
    relay_core::eval::run::load_runs().runs
}

/// Delete one past run and return the remaining history, newest first.
#[tauri::command]
fn delete_eval_run(id: String) -> Result<Vec<relay_core::eval::model::EvalRun>, String> {
    relay_core::eval::run::delete_run(&id).map(|store| store.runs)
}

/// The active evaluation's cancel token (at most one run at a time).
#[derive(Default)]
struct EvalJobs(Arc<Mutex<Option<relay_core::eval::run::EvalCancel>>>);

/// Stop the running evaluation. Returns `false` when nothing is running so a
/// stale double-click stays quiet.
#[tauri::command]
fn abort_eval(jobs: tauri::State<'_, EvalJobs>) -> bool {
    let Ok(slot) = jobs.0.lock() else {
        return false;
    };
    match slot.as_ref() {
        Some(cancel) => {
            cancel.cancel();
            true
        }
        None => false,
    }
}

/// Run the task-based evaluation for one provider model. Progress is emitted
/// as `eval-progress` events; the promise resolves with the stored run, or
/// rejects with `EVAL_CANCELLED` when the user pressed 中止 (nothing saved).
#[tauri::command]
async fn run_eval(
    app: tauri::AppHandle,
    jobs: tauri::State<'_, EvalJobs>,
    config_path: String,
    provider_id: String,
    model_key: String,
    profile: String,
    categories: Vec<String>,
    judge_provider: Option<String>,
    judge_model: Option<String>,
    concurrency: Option<usize>,
    timeout_secs: Option<u64>,
) -> Result<relay_core::eval::model::EvalRun, String> {
    use tauri::Emitter;
    let bank = relay_core::eval::bank::load_bank();
    let cancel = relay_core::eval::run::EvalCancel::default();
    {
        let mut slot = jobs.0.lock().map_err(|err| err.to_string())?;
        if slot.is_some() {
            return Err("已有评测在运行，请先中止或等待完成".into());
        }
        *slot = Some(cancel.clone());
    }
    let app_handle = app.clone();
    let sink = move |progress: relay_core::eval::run::EvalProgress| {
        if let Some(window) = app_handle.get_webview_window("main") {
            let _ = window.emit("eval-progress", &progress);
        }
    };
    let options = relay_core::eval::run::OwnedRunOptions {
        config_path: config_path.into(),
        provider: provider_id,
        model: model_key,
        profile,
        categories,
        judge_provider,
        judge_model,
        concurrency: concurrency.unwrap_or(2),
        timeout_secs: timeout_secs.unwrap_or(60),
        cancel: Some(cancel.clone()),
    };
    let result = relay_core::eval::run::run_evaluation_owned(&bank, options, &sink).await;
    if let Ok(mut slot) = jobs.0.lock() {
        if slot.as_ref().is_some_and(|current| current.same(&cancel)) {
            *slot = None;
        }
    }
    result
}

/// One snapshot for the workbench tabs: effective weights, calibration anchors
/// and the custom question bank.
#[tauri::command]
fn get_score_workbench() -> serde_json::Value {
    let mut book = relay_core::load_scorebook();
    if relay_core::ensure_default_questions(&mut book) {
        let _ = relay_core::save_scorebook(&book);
    }
    serde_json::json!({
        "weights": book.weights,
        "anchors": book
            .capability
            .iter()
            .map(|(id, anchor)| {
                serde_json::json!({
                    "id": id,
                    "aa": anchor.aa,
                    "swe": anchor.swe,
                    "tb": anchor.tb,
                    "lcb": anchor.lcb,
                    "eci": anchor.eci,
                    "note": anchor.note,
                })
            })
            .collect::<Vec<_>>(),
        "questions": book
            .questions
            .iter()
            .map(|(id, question)| serde_json::json!({ "id": id, "question": question }))
            .collect::<Vec<_>>(),
    })
}

#[tauri::command]
fn update_score_weights(weights: relay_core::Weights) -> Result<serde_json::Value, String> {
    relay_core::update_weights(weights)?;
    Ok(scorebook_summary(&relay_core::load_scorebook()))
}

#[tauri::command]
fn list_score_questions() -> Vec<(String, relay_core::Question)> {
    let book = relay_core::load_scorebook();
    book.questions.into_iter().collect()
}

#[tauri::command]
fn save_score_question(
    id: String,
    question: relay_core::Question,
) -> Result<Vec<(String, relay_core::Question)>, String> {
    relay_core::upsert_question(&id, question)?;
    let book = relay_core::load_scorebook();
    Ok(book.questions.into_iter().collect())
}

#[tauri::command]
fn delete_score_question(id: String) -> Result<Vec<(String, relay_core::Question)>, String> {
    relay_core::delete_question(&id)?;
    let book = relay_core::load_scorebook();
    Ok(book.questions.into_iter().collect())
}

#[tauri::command]
async fn run_measured_test(
    config_path: String,
    provider_id: String,
    model_key: String,
    question_id: String,
) -> Result<relay_core::MeasuredOutcome, String> {
    let book = relay_core::load_scorebook();
    let question = book
        .questions
        .get(&question_id)
        .ok_or_else(|| format!("题库中找不到题目 `{question_id}`"))?
        .clone();
    relay_core::run_measured_question(Path::new(&config_path), &provider_id, &model_key, &question)
        .await
}

#[tauri::command]
async fn generate_bank_questions(
    config_path: String,
    provider_id: String,
    model_key: String,
    dimension: String,
    count: Option<usize>,
    topic: Option<String>,
) -> Result<Vec<relay_core::Question>, String> {
    relay_core::generate_bank_questions(
        Path::new(&config_path),
        &provider_id,
        &model_key,
        &dimension,
        count.unwrap_or(3),
        topic.as_deref(),
    )
    .await
}

#[tauri::command]
fn upsert_score_anchor(
    id: String,
    anchor: relay_core::CapabilityAnchor,
) -> Result<serde_json::Value, String> {
    relay_core::upsert_anchor(&id, anchor)?;
    Ok(scorebook_summary(&relay_core::load_scorebook()))
}

#[tauri::command]
fn delete_score_anchor(id: String) -> Result<serde_json::Value, String> {
    relay_core::delete_anchor(&id)?;
    Ok(scorebook_summary(&relay_core::load_scorebook()))
}

/// Re-harvest calibration anchors from `<source>/model_scores.json`.
#[tauri::command]
fn sync_anchors(dir: Option<String>) -> Result<relay_core::AnchorSyncReport, String> {
    relay_core::sync_anchors(dir.as_deref().map(Path::new))
}

/// One calibration ping for an anchor model; writes measured throughput.
#[tauri::command]
async fn test_anchor_model(
    config_path: String,
    provider_id: String,
    model_key: String,
) -> Result<relay_core::MeasuredOutcome, String> {
    relay_core::run_anchor_check(Path::new(&config_path), &provider_id, &model_key).await
}

// ---------- background free-model verification ----------

#[derive(Default)]
struct FreeCheckJobs(Arc<std::sync::Mutex<std::collections::HashMap<String, Arc<AtomicBool>>>>);

#[tauri::command]
async fn start_free_check(
    app: tauri::AppHandle,
    jobs: tauri::State<'_, FreeCheckJobs>,
    config_path: String,
    provider_id: String,
) -> Result<String, String> {
    use tauri::Emitter;
    let job_id = relay_core::store::short_id("freecheck");
    let cancel = Arc::new(AtomicBool::new(false));
    jobs.0
        .lock()
        .map_err(|err| err.to_string())?
        .insert(job_id.clone(), cancel.clone());

    let app_handle = app.clone();
    let jobs_map = jobs.0.clone();
    let job_id_for_task = job_id.clone();
    tauri::async_runtime::spawn(async move {
        let sink: relay_core::free_check::ProgressSink = Arc::new(move |event| {
            if let Some(window) = app_handle.get_webview_window("main") {
                let _ = window.emit("free-check-event", &event);
            }
        });
        let result =
            relay_core::run_free_check(Path::new(&config_path), &provider_id, cancel, sink).await;
        if let Err(err) = result {
            eprintln!("relay: free check job {job_id_for_task} failed: {err}");
        }
        if let Ok(mut map) = jobs_map.lock() {
            map.remove(&job_id_for_task);
        }
    });
    Ok(job_id)
}

#[tauri::command]
async fn ai_free_audit(
    app: tauri::AppHandle,
    config_path: String,
    provider_id: String,
) -> Result<relay_core::AiFreeReport, String> {
    // The judge runs through the active chain on the local gateway, so the
    // user does not have to pick an extra "AI model" just for this.
    let running = app
        .state::<GatewayState>()
        .0
        .lock()
        .map(|guard| guard.is_some())
        .unwrap_or(false);
    if !running {
        start_gateway_inner(app.clone(), None).await?;
    }
    let settings = load_settings();
    let base = format!(
        "http://{}:{}/v1",
        settings.gateway.bind, settings.gateway.port
    );
    let key = if settings.gateway.allow_anonymous {
        None
    } else {
        Some(settings.gateway.token.clone()).filter(|token| !token.trim().is_empty())
    };
    let store = relay_core::load_chains();
    let judge = format!("relay/{}", store.active);
    let docs = relay_core::presets()
        .into_iter()
        .find(|preset| preset.id.eq_ignore_ascii_case(&provider_id))
        .map(|preset| preset.docs)
        .filter(|docs| !docs.trim().is_empty());
    relay_core::ai_classify_free(
        Path::new(&config_path),
        &provider_id,
        &base,
        key.as_deref(),
        &judge,
        docs.as_deref(),
    )
    .await
}

#[tauri::command]
fn cancel_free_check(jobs: tauri::State<'_, FreeCheckJobs>, job_id: String) -> bool {
    let cancelled = jobs
        .0
        .lock()
        .map_err(|err| err.to_string())
        .and_then(|map| {
            map.get(&job_id)
                .map(|cancel| {
                    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    true
                })
                .ok_or_else(|| "任务不存在或已结束".to_string())
        });
    cancelled.is_ok()
}

#[derive(Clone)]
struct ActiveRetest {
    job_id: String,
    progress: RetestProgress,
}

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct RetestProgress {
    phase: String,
    done: usize,
    total: usize,
    last_model: Option<String>,
    last_status: Option<String>,
}

#[derive(Default)]
struct RetestJobs(Arc<Mutex<std::collections::HashMap<String, ActiveRetest>>>);

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderRetestSnapshot {
    running: bool,
    job_id: Option<String>,
    progress: Option<RetestProgress>,
    report: Option<relay_core::ProviderRetestReport>,
}

#[tauri::command]
async fn start_provider_retest(
    app: tauri::AppHandle,
    jobs: tauri::State<'_, RetestJobs>,
    config_path: String,
    provider_id: String,
) -> Result<String, String> {
    let job_key = format!("{config_path}|{provider_id}");
    let job_id = relay_core::store::short_id("retest");
    {
        let mut map = jobs.0.lock().map_err(|err| err.to_string())?;
        if let Some(active) = map.get(&job_key) {
            return Err(format!(
                "该厂商正在进行真实可用性测试（{}），请等待完成。",
                active.job_id
            ));
        }
        map.insert(
            job_key.clone(),
            ActiveRetest {
                job_id: job_id.clone(),
                progress: RetestProgress {
                    phase: "starting".into(),
                    done: 0,
                    total: 0,
                    last_model: None,
                    last_status: None,
                },
            },
        );
    }

    let app_handle = app.clone();
    let jobs_map = jobs.0.clone();
    let job_id_for_task = job_id.clone();
    let key_for_task = job_key;
    tauri::async_runtime::spawn(async move {
        let app_for_sink = app_handle.clone();
        let map_for_sink = jobs_map.clone();
        let key_for_sink = key_for_task.clone();
        let job_for_sink = job_id_for_task.clone();
        let sink: relay_core::RetestSink = Arc::new(move |event| {
            match map_for_sink.lock() {
                Ok(mut map) => {
                    if let Some(active) = map.get_mut(&key_for_sink) {
                        if active.job_id == job_for_sink {
                            active.progress = RetestProgress {
                                phase: event.phase.clone(),
                                done: event.done,
                                total: event.total,
                                last_model: event.last_model.clone(),
                                last_status: event.last_status.clone(),
                            };
                        }
                    }
                }
                Err(err) => eprintln!("relay: retest progress lock poisoned: {err}"),
            }
            if let Some(window) = app_for_sink.get_webview_window("main") {
                let _ = window.emit("provider-retest-event", &event);
            }
        });
        let result =
            relay_core::run_provider_retest(Path::new(&config_path), &provider_id, sink).await;
        match result {
            Ok(report) => {
                if report.models_ok {
                    if let Err(err) = refresh_gateway(app_handle).await {
                        eprintln!(
                            "relay: gateway refresh after model list sync failed: {err}"
                        );
                    }
                }
            }
            Err(err) => {
                eprintln!("relay: provider retest job {job_id_for_task} failed: {err}")
            }
        }
        match jobs_map.lock() {
            Ok(mut map) => {
                let is_same_job = map
                    .get(&key_for_task)
                    .map(|active| active.job_id == job_id_for_task)
                    .unwrap_or(false);
                if is_same_job {
                    map.remove(&key_for_task);
                }
            }
            Err(err) => eprintln!("relay: retest jobs lock poisoned: {err}"),
        }
    });
    Ok(job_id)
}

#[tauri::command]
fn provider_retest_snapshot(
    jobs: tauri::State<'_, RetestJobs>,
    config_path: String,
    provider_id: String,
) -> Result<ProviderRetestSnapshot, String> {
    let job_key = format!("{config_path}|{provider_id}");
    let active = jobs
        .0
        .lock()
        .map_err(|err| err.to_string())?
        .get(&job_key)
        .cloned();
    let report = relay_core::load_provider_retest(Path::new(&config_path), &provider_id);
    Ok(match active {
        Some(active) => ProviderRetestSnapshot {
            running: true,
            job_id: Some(active.job_id),
            progress: Some(active.progress),
            report,
        },
        None => ProviderRetestSnapshot {
            running: false,
            job_id: None,
            progress: None,
            report,
        },
    })
}

#[tauri::command]
async fn validate_config(config_path: String) -> SchemaReport {
    relay_core::validate_config(Path::new(&config_path)).await
}

#[tauri::command]
fn create_config(path: String) -> Result<String, String> {
    relay_core::create_config(Path::new(&path))
}

#[tauri::command]
fn opencode_version() -> Option<String> {
    relay_core::detect_opencode_version()
}

#[tauri::command]
fn ensure_providers(path: String) -> Result<bool, String> {
    relay_core::ensure_providers(Path::new(&path))
}

#[tauri::command]
fn environment_report(project_dir: Option<String>) -> EnvironmentReport {
    relay_core::detect_environment(project_dir.map(PathBuf::from))
}

#[tauri::command]
async fn bootstrap_environment(project_dir: Option<String>) -> EnvironmentReport {
    let project = project_dir.map(PathBuf::from);
    tauri::async_runtime::spawn_blocking(move || relay_core::bootstrap_environment(project, true))
        .await
        .unwrap_or_else(|_| relay_core::detect_environment(None))
}

#[tauri::command]
async fn install_opencode() -> InstallResult {
    tauri::async_runtime::spawn_blocking(relay_core::install_opencode)
        .await
        .unwrap_or_else(|err| InstallResult {
            ok: false,
            command: String::new(),
            output: String::new(),
            exit_code: None,
            error: Some(format!("安装任务异常：{err}")),
            environment: relay_core::detect_environment(None),
        })
}

#[tauri::command]
fn add_provider(
    config_path: String,
    draft: relay_core::ProviderDraft,
    flavor: String,
) -> Result<relay_core::AddProviderResult, String> {
    relay_core::add_provider(Path::new(&config_path), &draft, &flavor)
}

#[tauri::command]
fn update_provider(
    config_path: String,
    draft: relay_core::ProviderDraft,
    _flavor: String,
) -> Result<relay_core::AddProviderResult, String> {
    relay_core::update_provider(Path::new(&config_path), &draft)
}

#[tauri::command]
async fn sync_provider_catalog(config_path: String, provider_id: String) -> Result<usize, String> {
    relay_core::modelsdev::sync_provider(Path::new(&config_path), &provider_id)
        .await
        .map_err(|err| format!("同步厂商目录失败：{err}"))
}

#[tauri::command]
async fn hide_unselected_models(config_path: String, provider_id: String) -> Result<usize, String> {
    relay_core::modelsdev::hide_builtin_unselected(Path::new(&config_path), &provider_id).await
}

#[tauri::command]
async fn hide_all_unselected_models(config_path: String) -> Result<usize, String> {
    relay_core::modelsdev::hide_all_unselected(Path::new(&config_path)).await
}

#[tauri::command]
async fn save_model_selection(
    app: tauri::AppHandle,
    config_path: String,
    provider_id: String,
    enabled: Vec<String>,
) -> Result<usize, String> {
    // Make sure models absent from the config (but present in OpenCode's
    // built-in catalog) get disabled stubs before applying the selection.
    let _ = relay_core::modelsdev::sync_provider(Path::new(&config_path), &provider_id).await;
    let changed = relay_core::set_model_selection(Path::new(&config_path), &provider_id, &enabled)?;
    if let Err(err) = refresh_gateway(app).await {
        eprintln!("relay: gateway refresh after model selection failed: {err}");
    }
    Ok(changed)
}

#[tauri::command]
async fn set_model_selection(
    app: tauri::AppHandle,
    config_path: String,
    provider_id: String,
    enabled: Vec<String>,
) -> Result<usize, String> {
    let changed = relay_core::set_model_selection(Path::new(&config_path), &provider_id, &enabled)?;
    if let Err(err) = refresh_gateway(app).await {
        eprintln!("relay: gateway refresh after model selection failed: {err}");
    }
    Ok(changed)
}

#[tauri::command]
async fn disable_model(
    app: tauri::AppHandle,
    config_path: String,
    provider_id: String,
    model_id: String,
) -> Result<(), String> {
    relay_core::disable_model(Path::new(&config_path), &provider_id, &model_id)?;
    if let Err(err) = refresh_gateway(app).await {
        eprintln!("relay: gateway refresh after model disable failed: {err}");
    }
    Ok(())
}

#[tauri::command]
async fn remove_model(
    app: tauri::AppHandle,
    config_path: String,
    provider_id: String,
    model_id: String,
) -> Result<bool, String> {
    let removed = relay_core::remove_model(Path::new(&config_path), &provider_id, &model_id)?;
    if removed {
        if let Err(err) = refresh_gateway(app).await {
            eprintln!("relay: gateway refresh after model remove failed: {err}");
        }
    }
    Ok(removed)
}

#[tauri::command]
async fn remove_models(
    app: tauri::AppHandle,
    config_path: String,
    provider_id: String,
    model_ids: Vec<String>,
) -> Result<usize, String> {
    let removed = relay_core::remove_models(Path::new(&config_path), &provider_id, &model_ids)?;
    if removed > 0 {
        if let Err(err) = refresh_gateway(app).await {
            eprintln!("relay: gateway refresh after batch model remove failed: {err}");
        }
    }
    Ok(removed)
}

#[tauri::command]
async fn import_candidates(
    app: tauri::AppHandle,
    targets: Vec<relay_core::CandidateTarget>,
) -> Result<relay_core::CandidateImportOutcome, String> {
    let outcome = relay_core::import_candidates(&targets)?;
    if !outcome.auto_activated_keys.is_empty() {
        if let Err(err) = refresh_gateway(app).await {
            eprintln!("relay: gateway refresh after candidate import failed: {err}");
        }
    }
    Ok(outcome)
}

#[tauri::command]
fn review_candidate(key: String) -> Result<bool, String> {
    relay_core::review_candidate(&key)
}

/// 启用一个已存在的模型条目（候选池「启用」按钮，只把该条目的 disabled 置回 false）。
#[tauri::command]
async fn enable_model(
    app: tauri::AppHandle,
    config_path: String,
    provider_id: String,
    model_id: String,
) -> Result<(), String> {
    relay_core::provider::enable_model(Path::new(&config_path), &provider_id, &model_id)?;
    if let Err(err) = refresh_gateway(app).await {
        eprintln!("relay: gateway refresh after model enable failed: {err}");
    }
    Ok(())
}

#[tauri::command]
fn remove_provider(
    config_path: String,
    provider_id: String,
) -> Result<relay_core::RemoveProviderResult, String> {
    relay_core::remove_provider(Path::new(&config_path), &provider_id)
}

#[tauri::command]
fn reorder_providers(config_path: String, ordered_ids: Vec<String>) -> Result<usize, String> {
    relay_core::reorder_providers(Path::new(&config_path), &ordered_ids)
}

#[tauri::command]
fn reorder_models(
    config_path: String,
    provider_id: String,
    ordered_ids: Vec<String>,
) -> Result<usize, String> {
    relay_core::reorder_models(Path::new(&config_path), &provider_id, &ordered_ids)
}

#[tauri::command]
fn read_config_sections(path: String, keys: Vec<String>) -> Result<serde_json::Value, String> {
    relay_core::read_sections(Path::new(&path), &keys)
}

#[tauri::command]
fn write_config_section(
    path: String,
    key: String,
    value: serde_json::Value,
) -> Result<relay_core::SectionWriteResult, String> {
    relay_core::set_section(Path::new(&path), &key, &value)
}

#[tauri::command]
fn preview_conversion(
    path: String,
    target: String,
) -> Result<relay_core::ConversionPreview, String> {
    relay_core::preview_conversion(Path::new(&path), &target)
}

#[tauri::command]
fn apply_conversion(
    path: String,
    target: String,
    expected_hash: Option<String>,
) -> Result<relay_core::ConversionResult, String> {
    relay_core::apply_conversion(Path::new(&path), &target, expected_hash.as_deref())
}

// ---------- catalog & scoring ----------

#[tauri::command]
fn refresh_catalog(project_dir: Option<String>) -> Catalog {
    let project = project_dir.map(PathBuf::from);
    let configs: Vec<ConfigSummary> = discover(project).iter().map(scan).collect();
    let catalog = catalog_from_configs(&configs);
    let _ = save_catalog(&catalog);
    catalog
}

#[tauri::command]
fn get_catalog() -> Catalog {
    load_catalog()
}

#[tauri::command]
async fn sync_models(config_path: String, provider_id: String) -> SyncOutcome {
    sync_provider(Path::new(&config_path), &provider_id).await
}

#[tauri::command]
fn get_scores() -> Vec<ScoredModel> {
    let catalog = load_catalog();
    let book = load_scorebook();
    score_catalog(&catalog, &book)
}

#[tauri::command]
fn get_scorebook() -> serde_json::Value {
    scorebook_summary(&load_scorebook())
}

#[tauri::command]
fn import_scores(dir: String) -> Result<ImportReport, String> {
    import_legacy(Path::new(&dir))
}

#[tauri::command]
fn recommend_models(limit: usize, include_unscored: bool) -> Vec<Recommendation> {
    let catalog = load_catalog();
    let book = load_scorebook();
    recommend(&score_catalog(&catalog, &book), limit, include_unscored)
}

// ---------- pipelines ----------

#[tauri::command]
fn get_pipelines() -> PipelineStore {
    load_pipelines()
}

#[tauri::command]
fn save_pipeline(pipeline: Pipeline) -> Result<PipelineStore, String> {
    upsert_pipeline(pipeline)
}

#[tauri::command]
fn remove_pipeline(id: String) -> Result<PipelineStore, String> {
    delete_pipeline(&id)
}

#[tauri::command]
fn activate_pipeline(id: String) -> Result<PipelineStore, String> {
    set_active_pipeline(&id)
}

// ---------- config health audit ----------

#[tauri::command]
async fn audit_models(
    config_path: String,
    provider_id: Option<String>,
    disable_broken: bool,
) -> Result<relay_core::AuditReport, String> {
    relay_core::audit_models(
        Path::new(&config_path),
        provider_id.as_deref(),
        disable_broken,
    )
    .await
}

// ---------- request diagnostics (chain gateway runtime log) ----------

#[tauri::command]
fn request_diag(limit: Option<usize>) -> relay_core::DiagSnapshot {
    relay_core::request_diag::snapshot_resolved(
        limit.unwrap_or(relay_core::request_diag::DEFAULT_EVENT_LIMIT),
    )
}

#[tauri::command]
fn clear_request_diag() -> relay_core::DiagSnapshot {
    relay_core::request_diag::clear()
}

#[tauri::command]
fn ignore_request_diag(models: Vec<String>) -> relay_core::DiagSnapshot {
    relay_core::request_diag::ignore_models(&models)
}

#[tauri::command]
fn restore_request_diag(models: Vec<String>) -> relay_core::DiagSnapshot {
    relay_core::request_diag::restore_models(&models)
}

/// 快速修复「从链路移出」：删除所有链路里引用 `models` 的步骤并保存。
/// 返回被修改的链路名；保存后会重建网关路由，让改动立即生效。
#[tauri::command]
async fn remove_models_from_chains(
    app: tauri::AppHandle,
    models: Vec<String>,
) -> Result<Vec<String>, String> {
    let removed = relay_core::remove_steps(&models)?;
    if !removed.is_empty() {
        if let Err(err) = refresh_gateway(app).await {
            eprintln!("relay: gateway refresh after chain step removal failed: {err}");
        }
    }
    Ok(removed)
}

// ---------- permanent ignores (config warnings / quick-fix issues) ----------

#[tauri::command]
fn permanent_ignores() -> relay_core::PermanentIgnores {
    relay_core::permanent_ignores::snapshot()
}

#[tauri::command]
fn ignore_permanent_warnings(
    keys: Vec<relay_core::WarningKey>,
) -> relay_core::PermanentIgnores {
    relay_core::permanent_ignores::ignore_warnings(&keys)
}

#[tauri::command]
fn restore_permanent_warnings(
    keys: Vec<relay_core::WarningKey>,
) -> relay_core::PermanentIgnores {
    relay_core::permanent_ignores::restore_warnings(&keys)
}

#[tauri::command]
fn ignore_permanent_issues(keys: Vec<relay_core::IssueKey>) -> relay_core::PermanentIgnores {
    relay_core::permanent_ignores::ignore_issues(&keys)
}

#[tauri::command]
fn restore_permanent_issues(keys: Vec<relay_core::IssueKey>) -> relay_core::PermanentIgnores {
    relay_core::permanent_ignores::restore_issues(&keys)
}

// ---------- chains (proxy chains → relay provider) ----------

#[tauri::command]
fn get_chains() -> ChainStore {
    relay_core::load_chains()
}

#[tauri::command]
async fn save_chain(app: tauri::AppHandle, chain: Chain) -> Result<ChainStore, String> {
    let store = relay_core::upsert_chain(chain)?;
    // A gateway restart hiccup must not fail the chain save itself.
    if let Err(err) = refresh_gateway(app).await {
        eprintln!("relay: gateway refresh after save_chain failed: {err}");
    }
    Ok(store)
}

#[tauri::command]
async fn delete_chain(app: tauri::AppHandle, id: String) -> Result<ChainStore, String> {
    let store = relay_core::delete_chain(&id)?;
    if let Err(err) = refresh_gateway(app).await {
        eprintln!("relay: gateway refresh after delete_chain failed: {err}");
    }
    Ok(store)
}

#[tauri::command]
async fn activate_chain(app: tauri::AppHandle, id: String) -> Result<ChainStore, String> {
    let store = relay_core::activate_chain(&id)?;
    if let Err(err) = refresh_gateway(app).await {
        eprintln!("relay: gateway refresh after activate_chain failed: {err}");
    }
    Ok(store)
}

fn gateway_write_target() -> (String, String) {
    let settings = load_settings();
    let base = format!(
        "http://{}:{}/v1",
        settings.gateway.bind, settings.gateway.port
    );
    let key = if settings.gateway.allow_anonymous {
        "relay".to_string()
    } else {
        settings.gateway.token.clone()
    };
    (base, key)
}

#[tauri::command]
fn preview_chain_write(config_path: String, chain_id: String) -> Result<WritePreview, String> {
    let store = relay_core::load_chains();
    let chains = relay_core::usable_chains(&store);
    let (base, key) = gateway_write_target();
    relay_core::preview_chains(Path::new(&config_path), &chains, &chain_id, &base, &key)
}

#[tauri::command]
async fn apply_chain_write(
    app: tauri::AppHandle,
    config_path: String,
    chain_id: String,
    expected_hash: String,
) -> Result<WriteResult, String> {
    let store = relay_core::load_chains();
    let chains = relay_core::usable_chains(&store);
    let (base, key) = gateway_write_target();
    let result = relay_core::apply_chains(
        Path::new(&config_path),
        &chains,
        &chain_id,
        &base,
        &key,
        Some(&expected_hash),
    )?;
    // Writing a config that references relay models needs a live gateway.
    if let Err(err) = refresh_gateway(app).await {
        eprintln!("relay: gateway refresh after chain write failed: {err}");
    }
    Ok(result)
}

fn pipeline_by_id(id: &str) -> Result<Pipeline, String> {
    load_pipelines()
        .pipelines
        .into_iter()
        .find(|pipeline| pipeline.id == id)
        .ok_or_else(|| format!("找不到策略 `{id}`"))
}

// ---------- writeback ----------

#[tauri::command]
fn preview_config(config_path: String, pipeline_id: String) -> Result<WritePreview, String> {
    let pipeline = pipeline_by_id(&pipeline_id)?;
    preview_write(Path::new(&config_path), &pipeline)
}

#[tauri::command]
fn apply_config(
    config_path: String,
    pipeline_id: String,
    expected_hash: String,
) -> Result<WriteResult, String> {
    let pipeline = pipeline_by_id(&pipeline_id)?;
    apply_write(Path::new(&config_path), &pipeline, Some(&expected_hash))
}

#[tauri::command]
fn get_snapshots(path: Option<String>) -> Result<Vec<SnapshotMeta>, String> {
    list_snapshots(path.as_deref())
}

#[tauri::command]
fn restore_snapshot_cmd(id: String) -> Result<String, String> {
    restore_snapshot(&id)
}

#[tauri::command]
fn diff_snapshot_cmd(id: String) -> Result<String, String> {
    relay_core::diff_snapshot(&id)
}

// ---------- exports ----------

#[tauri::command]
fn export_litellm_file(
    project_dir: Option<String>,
    output: String,
) -> Result<ExportResult, String> {
    export_litellm(project_dir.map(PathBuf::from), Path::new(&output))
}

#[tauri::command]
fn export_policy_file(project_dir: Option<String>, output: String) -> Result<ExportResult, String> {
    export_policy_json(project_dir.map(PathBuf::from), Path::new(&output))
}

#[derive(Clone, Default)]
struct GatewayState(Arc<Mutex<Option<relay_core::GatewayHandle>>>);

/// Serializes gateway restarts. Background refreshes (key save) and explicit
/// ones (chain save / manual start) must never stop/start the listener
/// concurrently, or the bind can race and leave the gateway down.
static GATEWAY_RESTART: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// True when any discovered OpenCode config references the local `relay`
/// provider — i.e. the chains have been written and the gateway must run.
fn config_uses_relay(project_dir: Option<String>) -> bool {
    discover(project_dir.map(PathBuf::from))
        .iter()
        .map(scan)
        .any(|config| {
            config
                .providers
                .iter()
                .any(|provider| provider.id == "relay")
        })
}

/// Restart the gateway (if running) so chain edits apply immediately.
async fn refresh_gateway(app: tauri::AppHandle) -> Result<(), String> {
    let _guard = GATEWAY_RESTART.lock().await;
    let state = app.state::<GatewayState>();
    let manager = state.0.clone();
    let running = manager.lock().map(|guard| guard.is_some()).unwrap_or(false);
    if running {
        let handle = manager.lock().ok().and_then(|mut guard| guard.take());
        if let Some(handle) = handle {
            handle.stop().await;
        }
    }
    if config_uses_relay(None) {
        let _ = start_gateway_inner(app, None).await?;
    }
    Ok(())
}

async fn start_gateway_inner(
    app: tauri::AppHandle,
    project_dir: Option<String>,
) -> Result<GatewayStatus, String> {
    let manager = app.state::<GatewayState>().0.clone();
    if let Ok(guard) = manager.lock() {
        if let Some(handle) = guard.as_ref() {
            return Ok(handle.status());
        }
    }

    let configs: Vec<ConfigSummary> = discover(project_dir.map(PathBuf::from))
        .iter()
        .map(scan)
        .collect();
    let chain_store = relay_core::load_chains();
    let chains = relay_core::usable_chains(&chain_store);
    let settings = load_settings();
    // A quick app restart can race the old process' socket release; retry the
    // bind briefly instead of leaving the gateway down for the whole session.
    let mut handle = None;
    let mut last_error = String::new();
    for attempt in 0..6u32 {
        match relay_core::start_gateway(&configs, &chains, &chain_store.active, &settings).await {
            Ok(started) => {
                handle = Some(started);
                break;
            }
            Err(err) => {
                let retryable = err.contains("绑定");
                last_error = err;
                if !retryable || attempt == 5 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            }
        }
    }
    let handle = handle.ok_or(last_error)?;
    let status = handle.status();
    if let Ok(mut guard) = manager.lock() {
        *guard = Some(handle);
    }
    Ok(status)
}

#[tauri::command]
async fn start_gateway(
    app: tauri::AppHandle,
    project_dir: Option<String>,
) -> Result<GatewayStatus, String> {
    let _guard = GATEWAY_RESTART.lock().await;
    start_gateway_inner(app, project_dir).await
}

#[tauri::command]
async fn stop_gateway(state: tauri::State<'_, GatewayState>) -> Result<(), String> {
    let handle = state.0.lock().ok().and_then(|mut guard| guard.take());
    if let Some(handle) = handle {
        handle.stop().await;
    }
    Ok(())
}

#[tauri::command]
fn gateway_status(state: tauri::State<'_, GatewayState>) -> Option<GatewayStatus> {
    state
        .0
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().map(|handle| handle.status()))
}

// ---------- settings ----------

#[tauri::command]
fn get_settings(app: tauri::AppHandle) -> Settings {
    let mut settings = load_settings();
    if let Ok(enabled) = app.autolaunch().is_enabled() {
        settings.autostart = enabled;
    }
    settings
}

#[tauri::command]
fn update_settings(app: tauri::AppHandle, mut settings: Settings) -> Result<Settings, String> {
    if !settings.show_tray {
        settings.close_to_tray = false;
        settings.start_hidden = false;
    }
    save_settings(&settings)?;

    let manager = app.autolaunch();
    let _ = if settings.autostart {
        manager.enable()
    } else {
        manager.disable()
    };

    if let Some(tray) = app.tray_by_id("main") {
        let _ = tray.set_visible(settings.show_tray);
    }
    Ok(settings)
}

#[tauri::command]
fn get_app_paths() -> AppPaths {
    app_paths()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let settings = load_settings();
    let setup_settings = settings.clone();

    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main(app);
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec!["--autostart"]),
        ))
        .plugin(
            tauri_plugin_window_state::Builder::default()
                // VISIBLE is deliberately excluded: this app decides when to
                // show the window (tray / start_hidden setting).
                .with_state_flags(
                    tauri_plugin_window_state::StateFlags::SIZE
                        | tauri_plugin_window_state::StateFlags::POSITION
                        | tauri_plugin_window_state::StateFlags::MAXIMIZED,
                )
                .build(),
        )
        .manage(GatewayState::default())
        .manage(FreeCheckJobs::default())
        .manage(RetestJobs::default())
        .manage(EvalJobs::default())
        .setup(move |app| {
            let open = MenuItem::with_id(app, "open", "打开 Relay", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &quit])?;

            let tray_icon =
                tauri::image::Image::from_bytes(include_bytes!("../icons/trayTemplate.png"))?;
            TrayIconBuilder::with_id("main")
                .icon(tray_icon)
                .menu(&menu)
                .show_menu_on_left_click(false)
                .icon_as_template(cfg!(target_os = "macos"))
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => show_main(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main(tray.app_handle());
                    }
                })
                .build(app)?;

            if let Some(tray) = app.tray_by_id("main") {
                let _ = tray.set_visible(setup_settings.show_tray);
            }

            let should_hide = setup_settings.start_hidden && setup_settings.show_tray;
            if !should_hide {
                show_main(app.handle());
            }

            // The gateway must be up whenever the config uses relay chains;
            // otherwise every relay/* model fails with a connection error.
            if setup_settings.gateway.autostart || config_uses_relay(None) {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(err) = start_gateway_inner(handle, None).await {
                        eprintln!("relay: gateway autostart failed: {err}");
                    }
                });
            }
            spawn_lifecycle_scheduler(app.handle().clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let settings = load_settings();
                if settings.close_to_tray && settings.show_tray {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            scan_configs,
            check_model_availability,
            model_availability,
            enable_model,
            app_version,
            create_config,
            add_provider,
            update_provider,
            remove_provider,
            set_model_selection,
            disable_model,
            remove_model,
            remove_models,
            import_candidates,
            review_candidate,
            save_model_selection,
            sync_provider_catalog,
            hide_unselected_models,
            hide_all_unselected_models,
            reorder_providers,
            reorder_models,
            read_config_sections,
            write_config_section,
            preview_conversion,
            apply_conversion,
            opencode_version,
            environment_report,
            bootstrap_environment,
            install_opencode,
            ensure_providers,
            list_presets,
            save_custom_preset,
            delete_custom_preset,
            probe_provider,
            cached_probe,
            clear_probe_cache,
            probe_draft,
            save_provider_secret,
            delete_provider_secret,
            vault_info,
            vault_ids,
            secret_status,
            export_secret_to_file,
            verify_free_models,
            update_score_weights,
            list_score_questions,
            save_score_question,
            delete_score_question,
            run_measured_test,
            generate_bank_questions,
            sync_anchors,
            test_anchor_model,
            upsert_score_anchor,
            delete_score_anchor,
            start_free_check,
            cancel_free_check,
            start_provider_retest,
            provider_retest_snapshot,
            ai_free_audit,
            preview_config_import,
            apply_config_import,
            export_config_redacted,
            validate_config,
            refresh_catalog,
            get_catalog,
            sync_models,
            get_scores,
            get_scorebook,
            get_score_workbench,
            get_eval_bank,
            import_eval_bank,
            list_eval_runs,
            delete_eval_run,
            run_eval,
            abort_eval,
            import_scores,
            recommend_models,
            get_pipelines,
            save_pipeline,
            remove_pipeline,
            activate_pipeline,
            preview_config,
            get_chains,
            audit_models,
            request_diag,
            clear_request_diag,
            ignore_request_diag,
            restore_request_diag,
            remove_models_from_chains,
            permanent_ignores,
            ignore_permanent_warnings,
            restore_permanent_warnings,
            ignore_permanent_issues,
            restore_permanent_issues,
            save_chain,
            delete_chain,
            activate_chain,
            preview_chain_write,
            apply_chain_write,
            apply_config,
            get_snapshots,
            restore_snapshot_cmd,
            diff_snapshot_cmd,
            export_litellm_file,
            export_policy_file,
            get_settings,
            update_settings,
            get_app_paths,
            start_gateway,
            stop_gateway,
            gateway_status
        ]);

    let mut app = builder
        .build(tauri::generate_context!())
        .expect("error while building Relay");

    #[cfg(target_os = "macos")]
    {
        if settings.start_hidden && settings.show_tray {
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
        }
    }

    app.run(|_app, _event| {});
}
