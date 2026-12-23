//! Relay core
//!
//! M0: discover OpenCode config files, parse JSONC, and extract a **redacted**
//! summary of providers and models for the UI.
//!
//! M1: keychain credentials, presets, connectivity probes, schema validation.
//!
//! M2–M4: model catalog, scoring, pipelines, safe writeback with snapshots,
//! and config exports. Config files are only written by explicit apply calls.

pub mod agent_http;
pub mod audit;
pub mod availability;
pub mod candidates;
pub mod catalog;
pub mod chains;
pub mod config_transfer;
pub mod convert;
pub mod create;
pub mod discovery;
pub mod environment;
pub mod eval;
pub mod eval_assets;
pub mod exports;
pub mod free_ai;
pub mod free_check;
pub mod gateway;
pub mod lifecycle;
pub mod measured;
pub mod modelsdev;
pub mod permanent_ignores;
pub mod pipeline;
pub mod presets;
pub mod probe;
pub mod probe_cache;
pub mod probe_guard;
pub mod provider;
pub mod request_diag;
pub mod retest;
pub mod scan;
pub mod schema;
pub mod scoring;
pub mod secrets;
pub mod sections;
pub mod settings;
pub mod store;
pub mod types;
pub mod vault;
pub mod writeback;

pub use audit::{audit_models, AuditReport, AuditRow};
pub use catalog::{
    catalog_from_configs, load_catalog, merge_models, save_catalog, sync_provider, Catalog,
    CatalogModel, SyncOutcome,
};
pub use chains::{
    activate as activate_chain, active_chain, delete as delete_chain, load_store as load_chains,
    remove_steps, save_store as save_chains, upsert as upsert_chain, usable_chains, Chain,
    ChainStore,
};
pub use config_transfer::{
    apply_config_import, export_config_redacted, preview_config_import, ConfigExportResult,
    ConfigImportAssessment, ConfigImportPreview, ConfigImportResult,
};
pub use convert::{apply_conversion, preview_conversion, ConversionPreview, ConversionResult};
pub use create::{create_config, detect_opencode_version, ensure_providers, schema_flavor};
pub use discovery::{discover, discover_in};
pub use environment::{
    bootstrap_environment, detect_environment, install_opencode, EnvironmentReport, InstallResult,
};
pub use exports::{export_litellm, export_policy_json, litellm_yaml, policy_json, ExportResult};
pub use free_ai::{ai_classify_free, AiFreeReport};
pub use free_check::{run_free_check, FreeCheckEvent, ProgressSink};
pub use gateway::{start_gateway, GatewayHandle, GatewayStats, GatewayStatus};
pub use measured::{
    generate_bank_questions, run_anchor_check, run_measured_question, MeasuredOutcome,
};
pub use permanent_ignores::{IssueIgnore, IssueKey, PermanentIgnores, WarningIgnore, WarningKey};
pub use pipeline::{
    active_pipeline, delete as delete_pipeline, load_store as load_pipelines, save_store,
    set_active as set_active_pipeline, upsert as upsert_pipeline, Pipeline, PipelineStore,
};
pub use presets::{
    builtin_presets, delete_custom_preset, load_custom_presets, presets, save_custom_preset, Preset,
};
pub use probe::{
    default_key_path, fetch_model_ids, normalize_base_url, probe_draft, probe_provider,
    provider_endpoint, verify_free_models, FreeModelCheck, FreeModelReport, ProbeResult,
};
pub use candidates::{
    import_candidates, review_candidate, CandidateImportOutcome, CandidateTarget,
};
pub use probe_cache::CachedProbe;
pub use retest::{
    load_provider_retest, run_provider_retest, ProviderRetestEvent, ProviderRetestReport,
    RetestSink,
};
pub use provider::{
    add_disabled_models, add_disabled_stubs, add_provider, apply_models, canonical_model_id,
    canonical_model_name, canonicalize_model_infos, disable_model, disable_models,
    auto_imported_model_keys, delisted_model_keys, mark_verified_free, model_ids, provider_ids, prune_models,
    remove_model, remove_models, remove_provider, reorder_models, reorder_providers,
    set_model_selection, update_model_relay_meta, update_provider, AddProviderResult,
    ModelRelayUpdate, ProviderDraft, RemoveProviderResult,
};
pub use request_diag::{DiagEvent, DiagModelRow, DiagSnapshot, DiagSummary, DiagTotals};
pub use scan::{scan, scan_text};
pub use schema::{validate_config, SchemaIssue, SchemaReport};
pub use scoring::{
    default_questions, delete_anchor, delete_question, ensure_default_questions, import_legacy,
    load_scorebook, recommend, record_provider_status, save_measured_throughput, save_scorebook,
    score_catalog, scorebook_summary, sync_anchors, update_weights, upsert_anchor, upsert_question,
    Ability, AnchorSyncReport, CapabilityAnchor, Contribution, ImportReport, Question,
    Recommendation, ScoreDetail, Scorebook, ScoredModel, Weights,
};
pub use secrets::{
    delete_secret, export_secret, load_secret, read_key_file, resolve_for_provider, save_secret,
    secret_exists, write_key_file, Credential, CredentialSource,
};
pub use sections::{read_sections, set_section, SectionWriteResult};
pub use settings::{
    app_paths, ensure_app_dir, load_settings, save_settings, AppPaths, GatewaySettings, Settings,
    WritebackSettings,
};
pub use types::*;
pub use vault::{
    delete_secret as vault_delete_secret, info as vault_info, load_secret as vault_load_secret,
    save_secret as vault_save_secret, VaultInfo,
};
pub use writeback::{
    apply as apply_write, apply_chains, create_snapshot, diff_snapshot, list_snapshots,
    preview as preview_write, preview_chains, restore_snapshot, SnapshotMeta, WritePreview,
    WriteResult,
};
