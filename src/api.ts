import { invoke } from "@tauri-apps/api/core";
import {
  mockAppPaths,
  mockEnvironment,
  mockCatalog,
  mockConfigs,
  mockPipelines,
  mockPresets,
  mockProbe,
  mockSchemaReport,
  mockScores,
  mockSettings,
  mockModelAvailability,
} from "./mock";
import type {
  AiFreeReport,
  AppPaths,
  Catalog,
  CandidateImportOutcome,
  CandidateImportTarget,
  ConfigSummary,
  ConfigImportAssessment,
  ConfigExportResult,
  ConfigImportPreview,
  ConfigImportResult,
  ConversionPreview,
  ConversionResult,
  EnvironmentReport,
  ExportResult,
  GatewayStatus,
  AddProviderResult,
  InstallResult,
  ImportReport,
  AuditReport,
  Chain,
  ChainStore,
  DiagSnapshot,
  IssueKey,
  PermanentIgnores,
  Pipeline,
  PipelineStore,
  Preset,
  FreeModelReport,
  ProbeResult,
  ProviderDraft,
  ProviderRetestSnapshot,
  Recommendation,
  SchemaReport,
  CachedProbe,
  RemoveProviderResult,
  VaultInfo,
  ScoredModel,
  ScorebookSummary,
  ScoreQuestion,
  MeasuredOutcome,
  EvalBankSummary,
  EvalBankView,
  EvalRun,
  WarningKey,
  Weights as WeightMap,
  ModelAvailabilityReport,
  Settings,
  SnapshotMeta,
  SyncOutcome,
  WritePreview,
  WriteResult,
} from "./types";

export function isTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/** Strip a leading `NN | ` order prefix from a mock provider name. */
function stripMockOrderPrefix(name: string): string {
  const trimmed = name.trimStart();
  const match = /^\d{1,3}\s*[|.:·-]\s*/.exec(trimmed);
  return match ? trimmed.slice(match[0].length) : name.trim();
}

function findMockConfig(configPath: string): ConfigSummary | undefined {
  return mockConfigs("__mock__").find((config) => config.file.path === configPath);
}

export async function scanConfigs(
  projectDir: string | null,
): Promise<ConfigSummary[]> {
  if (!isTauri()) {
    return mockConfigs(projectDir);
  }
  return invoke<ConfigSummary[]>("scan_configs", { projectDir });
}

export async function ensureProviders(path: string): Promise<boolean> {
  if (!isTauri()) return true;
  return invoke<boolean>("ensure_providers", { path });
}

export async function getOpencodeVersion(): Promise<string | null> {
  if (!isTauri()) return "2.3.2";
  return invoke<string | null>("opencode_version");
}

export async function createConfig(path: string): Promise<string> {
  if (!isTauri()) return path;
  return invoke<string>("create_config", { path });
}

/** Native confirmation dialog. `window.confirm` can return immediately in some
 * WebViews, which made callers delete before the user pressed Cancel. */
export async function confirmAction(message: string, title = "Relay"): Promise<boolean> {
  if (!isTauri()) return window.confirm(message);
  const { confirm } = await import("@tauri-apps/plugin-dialog");
  return confirm(message, { title, kind: "warning" });
}

export async function pickProjectDir(): Promise<string | null> {
  if (!isTauri()) {
    return "~/code/acme";
  }
  const { open } = await import("@tauri-apps/plugin-dialog");
  const selected = await open({
    directory: true,
    multiple: false,
    title: "选择项目目录",
  });
  return typeof selected === "string" ? selected : null;
}

export async function revealPath(path: string): Promise<void> {
  if (!isTauri()) return;
  const { revealItemInDir } = await import("@tauri-apps/plugin-opener");
  await revealItemInDir(path);
}

export async function openExternal(url: string): Promise<void> {
  if (!isTauri()) {
    window.open(url, "_blank", "noopener,noreferrer");
    return;
  }
  const { openUrl } = await import("@tauri-apps/plugin-opener");
  await openUrl(url);
}

export async function getVersion(): Promise<string> {
  if (!isTauri()) return "0.1.0-dev";
  return invoke<string>("app_version");
}

// ---------- presets ----------

export async function listPresets(): Promise<Preset[]> {
  if (!isTauri()) return [...mockPresets];
  return invoke<Preset[]>("list_presets");
}

// ---------- probes ----------

export async function saveCustomPreset(preset: Preset): Promise<Preset[]> {
  if (!isTauri()) {
    const index = mockPresets.findIndex((item) => item.id === preset.id);
    if (index >= 0) mockPresets[index] = preset;
    else mockPresets.push(preset);
    return [...mockPresets];
  }
  return invoke<Preset[]>("save_custom_preset", { preset });
}

export async function deleteCustomPreset(id: string): Promise<Preset[]> {
  if (!isTauri()) {
    const index = mockPresets.findIndex((item) => item.id === id);
    if (index >= 0) mockPresets.splice(index, 1);
    return [...mockPresets];
  }
  return invoke<Preset[]>("delete_custom_preset", { id });
}

export async function probeProvider(
  configPath: string,
  providerId: string,
  mode: "models" | "chat",
  model?: string,
): Promise<ProbeResult> {
  if (!isTauri()) return mockProbe(mode);
  return invoke<ProbeResult>("probe_provider", {
    configPath,
    providerId,
    mode,
    model: model ?? null,
  });
}

/** Send a tiny real completion per enabled model and report gateway-side cost. */
export async function verifyFreeModels(
  configPath: string,
  providerId: string,
): Promise<FreeModelReport> {
  if (!isTauri()) {
    throw new Error("免费模型检测仅在桌面应用中可用");
  }
  return invoke<FreeModelReport>("verify_free_models", {
    configPath,
    providerId,
  });
}

/** Start a background free-model job; returns the job id. The job keeps
 * running while the user navigates away and applies its result silently. */
export async function startFreeCheck(
  configPath: string,
  providerId: string,
): Promise<string> {
  if (!isTauri()) {
    throw new Error("免费模型检测仅在桌面应用中可用");
  }
  return invoke<string>("start_free_check", { configPath, providerId });
}

export async function aiFreeAudit(
  configPath: string,
  providerId: string,
): Promise<AiFreeReport> {
  if (!isTauri()) {
    return {
      providerId,
      judge: "relay/daily",
      page: null,
      checked: 0,
      free: [],
      paid: [],
      unknown: [],
      raw: null,
    };
  }
  return invoke<AiFreeReport>("ai_free_audit", { configPath, providerId });
}

export async function cancelFreeCheck(jobId: string): Promise<boolean> {
  if (!isTauri()) return false;
  return invoke<boolean>("cancel_free_check", { jobId });
}

/** 启动受保护的厂商真实可用性验证；任务在后端运行，界面可离开后恢复。 */
export async function startProviderRetest(
  configPath: string,
  providerId: string,
): Promise<string> {
  if (!isTauri()) {
    throw new Error("真实可用性验证仅在桌面应用中可用");
  }
  return invoke<string>("start_provider_retest", { configPath, providerId });
}

export async function providerRetestSnapshot(
  configPath: string,
  providerId: string,
): Promise<ProviderRetestSnapshot> {
  if (!isTauri()) {
    return { running: false, jobId: null, progress: null, report: null };
  }
  return invoke<ProviderRetestSnapshot>("provider_retest_snapshot", {
    configPath,
    providerId,
  });
}

export interface DraftProbe {
  baseUrl: string;
  authStyle: string;
  model?: string | null;
  apiKey?: string | null;
  envRef?: string | null;
  mode: "models" | "chat";
}

export async function probeDraft(input: DraftProbe): Promise<ProbeResult> {
  if (!isTauri()) return mockProbe(input.mode);
  return invoke<ProbeResult>("probe_draft", {
    baseUrl: input.baseUrl,
    authStyle: input.authStyle,
    model: input.model ?? null,
    apiKey: input.apiKey ?? null,
    envRef: input.envRef ?? null,
    mode: input.mode,
  });
}

// ---------- credentials ----------

const mockKey = (providerId: string) => `relay.mock.secret.${providerId}`;

export async function saveProviderSecret(
  providerId: string,
  secret: string,
): Promise<void> {
  if (!isTauri()) {
    localStorage.setItem(mockKey(providerId), secret);
    return;
  }
  return invoke("save_provider_secret", { providerId, secret });
}

export async function deleteProviderSecret(providerId: string): Promise<void> {
  if (!isTauri()) {
    localStorage.removeItem(mockKey(providerId));
    return;
  }
  return invoke("delete_provider_secret", { providerId });
}

export async function secretStatus(providerId: string): Promise<boolean> {
  if (!isTauri()) {
    return Boolean(localStorage.getItem(mockKey(providerId)));
  }
  return invoke<boolean>("secret_status", { providerId });
}

export async function exportSecretToFile(
  providerId: string,
  path: string,
): Promise<string> {
  if (!isTauri()) return path;
  return invoke<string>("export_secret_to_file", { providerId, path });
}

// ---------- schema ----------

export async function validateConfig(path: string): Promise<SchemaReport> {
  if (!isTauri()) return mockSchemaReport;
  return invoke<SchemaReport>("validate_config", { configPath: path });
}

// ---------- catalog & scoring ----------

export async function refreshCatalog(projectDir: string | null): Promise<Catalog> {
  if (!isTauri()) return mockCatalog;
  return invoke<Catalog>("refresh_catalog", { projectDir });
}

export async function hideAllUnselectedModels(
  configPath: string,
): Promise<number> {
  if (!isTauri()) return 0;
  return invoke<number>("hide_all_unselected_models", { configPath });
}

export async function getCatalog(): Promise<Catalog> {
  if (!isTauri()) return mockCatalog;
  return invoke<Catalog>("get_catalog");
}

// ---------- model availability ----------

export async function getModelAvailability(): Promise<ModelAvailabilityReport> {
  if (!isTauri()) return mockModelAvailability;
  return invoke<ModelAvailabilityReport>("model_availability");
}

/** Run the daily check now; resolves with the fresh report. */
export async function checkModelAvailability(
  projectDir: string | null,
): Promise<ModelAvailabilityReport> {
  if (!isTauri()) return mockModelAvailability;
  return invoke<ModelAvailabilityReport>("check_model_availability", { projectDir });
}

export async function syncModels(
  configPath: string,
  providerId: string,
): Promise<SyncOutcome> {
  if (!isTauri()) {
    return {
      provider: providerId,
      fetched: 42,
      added: 0,
      available: 42,
      error: null,
    };
  }
  return invoke<SyncOutcome>("sync_models", { configPath, providerId });
}

export async function getScores(): Promise<ScoredModel[]> {
  if (!isTauri()) return mockScores;
  return invoke<ScoredModel[]>("get_scores");
}

export async function getScorebook(): Promise<ScorebookSummary> {
  if (!isTauri()) {
    return {
      updated: "2026-11-13",
      anchors: 10,
      proxies: 11,
      vendors: 21,
      measured: 9,
      overrides: 4,
      ability: 117,
      throughput: 40,
      providerStatus: 4,
      modelStatus: 8,
    };
  }
  return invoke<ScorebookSummary>("get_scorebook");
}

// ---------- config health audit ----------

export async function auditModels(
  configPath: string,
  providerId: string | null,
  disableBroken: boolean,
): Promise<AuditReport> {
  return invoke<AuditReport>("audit_models", {
    configPath,
    providerId,
    disableBroken,
  });
}

// ---------- request diagnostics ----------

function emptyDiagSnapshot(): DiagSnapshot {
  return {
    summary: {
      totals: {
        requests: 0,
        attempts: 0,
        ok: 0,
        stepFailures: 0,
        rateLimited: 0,
        chainFailures: 0,
        affectedModels: 0,
      },
      models: [],
      since: null,
      updated: null,
      maxEvents: 2000,
    },
    events: [],
    totalEvents: 0,
  };
}

export async function getRequestDiag(limit = 200): Promise<DiagSnapshot> {
  if (!isTauri()) return emptyDiagSnapshot();
  return invoke<DiagSnapshot>("request_diag", { limit });
}

export async function clearRequestDiag(): Promise<DiagSnapshot> {
  if (!isTauri()) return emptyDiagSnapshot();
  return invoke<DiagSnapshot>("clear_request_diag");
}

/** 忽略指定 `provider/model` 的当前问题（不再计入统计与快速修复）。 */
export async function ignoreRequestDiag(models: string[]): Promise<DiagSnapshot> {
  if (!isTauri()) return emptyDiagSnapshot();
  return invoke<DiagSnapshot>("ignore_request_diag", { models });
}

/** 恢复被忽略的问题。 */
export async function restoreRequestDiag(models: string[]): Promise<DiagSnapshot> {
  if (!isTauri()) return emptyDiagSnapshot();
  return invoke<DiagSnapshot>("restore_request_diag", { models });
}

/** 从所有链路里移除这些 `provider/model` 步骤，返回被修改的链路名。 */
export async function removeModelsFromChains(models: string[]): Promise<string[]> {
  if (!isTauri()) return [];
  return invoke<string[]>("remove_models_from_chains", { models });
}

// ---------- permanent ignores (config warnings / quick-fix issues) ----------

function emptyPermanentIgnores(): PermanentIgnores {
  return { warnings: [], issues: [] };
}

export async function getPermanentIgnores(): Promise<PermanentIgnores> {
  if (!isTauri()) return emptyPermanentIgnores();
  return invoke<PermanentIgnores>("permanent_ignores");
}

export async function ignorePermanentWarnings(
  keys: WarningKey[],
): Promise<PermanentIgnores> {
  if (!isTauri()) return emptyPermanentIgnores();
  return invoke<PermanentIgnores>("ignore_permanent_warnings", { keys });
}

export async function restorePermanentWarnings(
  keys: WarningKey[],
): Promise<PermanentIgnores> {
  if (!isTauri()) return emptyPermanentIgnores();
  return invoke<PermanentIgnores>("restore_permanent_warnings", { keys });
}

export async function ignorePermanentIssues(
  keys: IssueKey[],
): Promise<PermanentIgnores> {
  if (!isTauri()) return emptyPermanentIgnores();
  return invoke<PermanentIgnores>("ignore_permanent_issues", { keys });
}

export async function restorePermanentIssues(
  keys: IssueKey[],
): Promise<PermanentIgnores> {
  if (!isTauri()) return emptyPermanentIgnores();
  return invoke<PermanentIgnores>("restore_permanent_issues", { keys });
}

// ---------- chains ----------

export async function getChains(): Promise<ChainStore> {
  if (!isTauri()) return { active: "daily", chains: [] };
  return invoke<ChainStore>("get_chains");
}

export async function saveChain(chain: Chain): Promise<ChainStore> {
  return invoke<ChainStore>("save_chain", { chain });
}

export async function deleteChain(id: string): Promise<ChainStore> {
  return invoke<ChainStore>("delete_chain", { id });
}

export async function activateChain(id: string): Promise<ChainStore> {
  return invoke<ChainStore>("activate_chain", { id });
}

export async function previewChainWrite(
  configPath: string,
  chainId: string,
): Promise<WritePreview> {
  return invoke<WritePreview>("preview_chain_write", { configPath, chainId });
}

export async function applyChainWrite(
  configPath: string,
  chainId: string,
  expectedHash: string,
): Promise<WriteResult> {
  return invoke<WriteResult>("apply_chain_write", {
    configPath,
    chainId,
    expectedHash,
  });
}

// ---------- scoring workbench ----------

export interface ScoreWorkbenchState {
  weights: WeightMap;
  anchors: Array<{
    id: string;
    aa: number | null;
    swe: number | null;
    tb: number | null;
    lcb: number | null;
    eci: number | null;
    note: string | null;
  }>;
  questions: Array<{ id: string; question: ScoreQuestion }>;
}

export async function getScoreWorkbench(): Promise<ScoreWorkbenchState> {
  if (!isTauri()) {
    return {
      weights: {
        aa: 0.35, swe: 0.25, tb: 0.2, lcb: 0.1, eci: 0.1,
        capability: 0.6, quota: 0.45, context: 0.25, speed: 0.2, stability: 0.1,
      },
      anchors: [],
      questions: [],
    };
  }
  return invoke<ScoreWorkbenchState>("get_score_workbench");
}

export async function updateScoreWeights(
  weights: Record<string, number>,
): Promise<ScorebookSummary> {
  if (!isTauri()) {
    return getScorebook();
  }
  return invoke<ScorebookSummary>("update_score_weights", { weights });
}

export async function listScoreQuestions(): Promise<
  Array<{ id: string; question: ScoreQuestion }>
> {
  if (!isTauri()) return [];
  return invoke<Array<{ id: string; question: ScoreQuestion }>>(
    "list_score_questions",
  );
}

export async function saveScoreQuestion(
  id: string,
  question: ScoreQuestion,
): Promise<Array<{ id: string; question: ScoreQuestion }>> {
  if (!isTauri()) return [];
  return invoke<Array<{ id: string; question: ScoreQuestion }>>(
    "save_score_question",
    { id, question },
  );
}

export async function deleteScoreQuestion(
  id: string,
): Promise<Array<{ id: string; question: ScoreQuestion }>> {
  if (!isTauri()) return [];
  return invoke<Array<{ id: string; question: ScoreQuestion }>>(
    "delete_score_question",
    { id },
  );
}

export async function runMeasuredTest(
  configPath: string,
  providerId: string,
  modelKey: string,
  questionId: string,
): Promise<MeasuredOutcome> {
  if (!isTauri()) {
    throw new Error("实测仅在桌面应用中可用");
  }
  return invoke<MeasuredOutcome>("run_measured_test", {
    configPath,
    providerId,
    modelKey,
    questionId,
  });
}

export async function upsertScoreAnchor(
  id: string,
  anchor: Record<string, unknown>,
): Promise<ScorebookSummary> {
  if (!isTauri()) return getScorebook();
  return invoke<ScorebookSummary>("upsert_score_anchor", { id, anchor });
}

export interface AnchorSyncReport {
  source: string;
  total: number;
  added: number;
  updated: number;
  unchanged: number;
  updatedAt: string | null;
}

export async function syncAnchors(dir?: string | null): Promise<AnchorSyncReport> {
  if (!isTauri()) {
    return { source: "", total: 0, added: 0, updated: 0, unchanged: 0, updatedAt: null };
  }
  return invoke<AnchorSyncReport>("sync_anchors", { dir: dir ?? null });
}

export async function testAnchorModel(
  configPath: string,
  providerId: string,
  modelKey: string,
): Promise<MeasuredOutcome> {
  if (!isTauri()) {
    throw new Error("锚点测试仅在桌面应用中可用");
  }
  return invoke<MeasuredOutcome>("test_anchor_model", {
    configPath,
    providerId,
    modelKey,
  });
}

export async function generateBankQuestions(
  configPath: string,
  providerId: string,
  modelKey: string,
  dimension: string,
  count: number,
  topic: string,
): Promise<ScoreQuestion[]> {
  if (!isTauri()) {
    throw new Error("AI 生成仅在桌面应用中可用");
  }
  return invoke<ScoreQuestion[]>("generate_bank_questions", {
    configPath,
    providerId,
    modelKey,
    dimension,
    count,
    topic: topic || null,
  });
}

export async function deleteScoreAnchor(id: string): Promise<ScorebookSummary> {
  if (!isTauri()) return getScorebook();
  return invoke<ScorebookSummary>("delete_score_anchor", { id });
}

export async function importScores(dir: string): Promise<ImportReport> {
  if (!isTauri()) {
    return {
      dir,
      anchors: 10,
      proxies: 11,
      vendors: 21,
      measured: 9,
      overrides: 4,
      ability: 117,
      throughput: 40,
      providerStatus: 4,
      modelStatus: 8,
      updated: "2026-11-13",
    };
  }
  return invoke<ImportReport>("import_scores", { dir });
}

export async function recommendModels(
  limit: number,
  includeUnscored: boolean,
): Promise<Recommendation[]> {
  if (!isTauri()) {
    return mockScores.slice(0, limit).map((model) => ({
      key: model.key,
      provider: model.provider,
      modelId: model.modelId,
      total: model.score.total,
      operational: model.score.operational,
      tier: model.score.tier,
      confidence: model.score.confidence,
      reason: model.score.how === "exact" ? "A 层 · 同款锚点" : "B 层 · 同族代理",
    }));
  }
  return invoke<Recommendation[]>("recommend_models", {
    limit,
    includeUnscored,
  });
}

// ---------- pipelines ----------

export async function getPipelines(): Promise<PipelineStore> {
  if (!isTauri()) return mockPipelines;
  return invoke<PipelineStore>("get_pipelines");
}

export async function savePipeline(pipeline: Pipeline): Promise<PipelineStore> {
  if (!isTauri()) {
    const index = mockPipelines.pipelines.findIndex((item) => item.id === pipeline.id);
    if (index >= 0) mockPipelines.pipelines[index] = pipeline;
    else mockPipelines.pipelines.push(pipeline);
    return mockPipelines;
  }
  return invoke<PipelineStore>("save_pipeline", { pipeline });
}

export async function removePipeline(id: string): Promise<PipelineStore> {
  if (!isTauri()) {
    mockPipelines.pipelines = mockPipelines.pipelines.filter((item) => item.id !== id);
    return mockPipelines;
  }
  return invoke<PipelineStore>("remove_pipeline", { id });
}

export async function activatePipeline(id: string): Promise<PipelineStore> {
  if (!isTauri()) {
    mockPipelines.active = id;
    return mockPipelines;
  }
  return invoke<PipelineStore>("activate_pipeline", { id });
}

// ---------- writeback ----------

export async function previewConfig(
  configPath: string,
  pipelineId: string,
): Promise<WritePreview> {
  if (!isTauri()) {
    return {
      path: configPath,
      beforeHash: "mock-hash",
      diff: "--- before\n+++ after\n@@\n-  \"model\": \"old/model\"\n+  \"model\": \"openrouter/anthropic/claude-sonnet-5-5\"\n",
      changed: true,
      warnings: ["浏览器预览：未执行真实写回。"],
      beforeModel: "old/model",
      afterModel: "openrouter/anthropic/claude-sonnet-5-5",
      selected: ["openrouter/anthropic/claude-sonnet-5-5"],
    };
  }
  return invoke<WritePreview>("preview_config", { configPath, pipelineId });
}

export async function applyConfig(
  configPath: string,
  pipelineId: string,
  expectedHash: string,
): Promise<WriteResult> {
  if (!isTauri()) {
    return {
      path: configPath,
      snapshotId: "mock-snapshot",
      afterHash: "mock-after",
      changed: true,
      warnings: [],
    };
  }
  return invoke<WriteResult>("apply_config", {
    configPath,
    pipelineId,
    expectedHash,
  });
}

export async function getSnapshots(path?: string | null): Promise<SnapshotMeta[]> {
  if (!isTauri()) return [];
  return invoke<SnapshotMeta[]>("get_snapshots", { path: path ?? null });
}

export async function restoreSnapshot(id: string): Promise<string> {
  if (!isTauri()) return "mock";
  return invoke<string>("restore_snapshot_cmd", { id });
}

export async function diffSnapshot(id: string): Promise<string> {
  if (!isTauri()) return "";
  return invoke<string>("diff_snapshot_cmd", { id });
}

// ---------- exports ----------

export async function exportLitellm(
  projectDir: string | null,
  output: string,
): Promise<ExportResult> {
  if (!isTauri()) {
    return { path: output, bytes: 1024, warnings: ["浏览器预览：未写入文件。"] };
  }
  return invoke<ExportResult>("export_litellm_file", { projectDir, output });
}

export async function exportPolicy(
  projectDir: string | null,
  output: string,
): Promise<ExportResult> {
  if (!isTauri()) {
    return { path: output, bytes: 2048, warnings: [] };
  }
  return invoke<ExportResult>("export_policy_file", { projectDir, output });
}

// ---------- settings ----------

export async function getSettings(): Promise<Settings> {
  if (!isTauri()) return mockSettings;
  return invoke<Settings>("get_settings");
}

export async function updateSettings(settings: Settings): Promise<Settings> {
  if (!isTauri()) {
    Object.assign(mockSettings, settings);
    return mockSettings;
  }
  return invoke<Settings>("update_settings", { settings });
}

export async function getAppPaths(): Promise<AppPaths> {
  if (!isTauri()) return mockAppPaths;
  return invoke<AppPaths>("get_app_paths");
}

export async function pickDirectory(title = "选择目录"): Promise<string | null> {
  if (!isTauri()) return "~/.config/ai";
  const { open } = await import("@tauri-apps/plugin-dialog");
  const selected = await open({ directory: true, multiple: false, title });
  return typeof selected === "string" ? selected : null;
}

export async function pickSavePath(defaultPath: string): Promise<string | null> {
  if (!isTauri()) return defaultPath;
  const { save } = await import("@tauri-apps/plugin-dialog");
  return save({ defaultPath });
}

export async function pickConfigFile(): Promise<string | null> {
  if (!isTauri()) return null;
  const { open } = await import("@tauri-apps/plugin-dialog");
  const selected = await open({
    directory: false,
    multiple: false,
    title: "选择 OpenCode 配置文件",
    filters: [{ name: "OpenCode config", extensions: ["json", "jsonc"] }],
  });
  return typeof selected === "string" ? selected : null;
}

export async function previewConfigImport(
  sourcePath: string,
  targetPath: string,
): Promise<ConfigImportAssessment> {
  if (!isTauri()) {
    throw new Error("配置导入仅在桌面应用中可用");
  }
  return invoke<ConfigImportAssessment>("preview_config_import", {
    sourcePath,
    targetPath,
  });
}

export async function applyConfigImport(
  preview: ConfigImportPreview,
): Promise<ConfigImportResult> {
  if (!isTauri()) {
    throw new Error("配置导入仅在桌面应用中可用");
  }
  return invoke<ConfigImportResult>("apply_config_import", {
    sourcePath: preview.sourcePath,
    targetPath: preview.targetPath,
    expectedSourceHash: preview.sourceHash,
    expectedTargetHash: preview.targetHash,
  });
}

export async function exportConfigRedacted(
  sourcePath: string,
  outputPath: string,
): Promise<ConfigExportResult> {
  if (!isTauri()) {
    throw new Error("配置导出仅在桌面应用中可用");
  }
  return invoke<ConfigExportResult>("export_config_redacted", {
    sourcePath,
    outputPath,
  });
}

// ---------- gateway ----------

export async function startGateway(
  projectDir: string | null,
): Promise<GatewayStatus> {
  if (!isTauri()) {
    return {
      running: true,
      port: 4010,
      startedAt: Math.floor(Date.now() / 1000),
      order: ["openrouter/anthropic/claude-sonnet-5-5"],
      stats: { requests: 0, failures: 0, fallbacks: 0, perModel: {}, lastError: null },
    };
  }
  return invoke<GatewayStatus>("start_gateway", { projectDir });
}

export async function stopGateway(): Promise<void> {
  if (!isTauri()) return;
  return invoke("stop_gateway");
}

export async function gatewayStatus(): Promise<GatewayStatus | null> {
  if (!isTauri()) return null;
  return invoke<GatewayStatus | null>("gateway_status");
}

// ---------- environment ----------

export async function getEnvironment(
  projectDir: string | null,
): Promise<EnvironmentReport> {
  if (!isTauri()) return mockEnvironment;
  return invoke<EnvironmentReport>("environment_report", { projectDir });
}

export async function bootstrapEnvironment(
  projectDir: string | null,
): Promise<EnvironmentReport> {
  if (!isTauri()) {
    if (window.location.search.includes("noopencode=1")) {
      return { ...mockEnvironment, opencode: null, configExists: false, configFlavor: "unknown" };
    }
    if (window.location.search.includes("empty=1")) {
      return { ...mockEnvironment, configExists: true, configCreated: true };
    }
    return mockEnvironment;
  }
  return invoke<EnvironmentReport>("bootstrap_environment", { projectDir });
}

export async function installOpencode(): Promise<InstallResult> {
  if (!isTauri()) {
    return {
      ok: true,
      command: mockEnvironment.installCommand,
      output: "mock install finished",
      exitCode: 0,
      error: null,
      environment: mockEnvironment,
    };
  }
  return invoke<InstallResult>("install_opencode");
}

export async function updateProvider(
  configPath: string,
  draft: ProviderDraft,
  flavor: "v1" | "v2" | string,
): Promise<AddProviderResult> {
  if (!isTauri()) {
    return { path: configPath, providerId: draft.id, flavor: "v2", hash: "mock" };
  }
  return invoke<AddProviderResult>("update_provider", { configPath, draft, flavor });
}

export async function addProvider(
  configPath: string,
  draft: ProviderDraft,
  flavor: string,
): Promise<AddProviderResult> {
  if (!isTauri()) {
    return { path: configPath, providerId: draft.id, flavor, hash: "mock" };
  }
  return invoke<AddProviderResult>("add_provider", {
    configPath,
    draft,
    flavor,
  });
}

export async function previewConversion(
  path: string,
  target = "v2",
): Promise<ConversionPreview> {
  if (!isTauri()) {
    return {
      path,
      currentFlavor: "v1",
      targetFlavor: target,
      providerCount: 0,
      modelCount: 0,
      changed: false,
      beforeHash: "mock",
      diff: "",
      warnings: [],
    };
  }
  return invoke<ConversionPreview>("preview_conversion", { path, target });
}

export async function applyConversion(
  path: string,
  target: string,
  expectedHash: string,
): Promise<ConversionResult> {
  if (!isTauri()) {
    return {
      path,
      snapshotId: "mock",
      flavor: target,
      hash: "mock",
      changed: false,
      warnings: [],
    };
  }
  return invoke<ConversionResult>("apply_conversion", {
    path,
    target,
    expectedHash,
  });
}

export async function vaultInfo(): Promise<VaultInfo> {
  if (!isTauri()) {
    return {
      path: "mock/secrets.vault",
      exists: false,
      keyRef: "none",
      entries: 0,
      ok: true,
      error: null,
    };
  }
  return invoke<VaultInfo>("vault_info");
}

export async function vaultIds(): Promise<string[]> {
  if (!isTauri()) return [];
  return invoke<string[]>("vault_ids");
}

export async function cachedProbe(
  configPath: string,
  providerId: string,
  mode: string,
): Promise<CachedProbe | null> {
  if (!isTauri()) return null;
  return invoke<CachedProbe | null>("cached_probe", {
    configPath,
    providerId,
    mode,
  });
}

export async function clearProbeCache(
  configPath: string,
  providerId: string,
): Promise<void> {
  if (!isTauri()) return;
  await invoke("clear_probe_cache", { configPath, providerId });
}

export async function removeProvider(
  configPath: string,
  providerId: string,
): Promise<RemoveProviderResult> {
  if (!isTauri()) {
    return { path: configPath, providerId, removed: true, hash: "mock" };
  }
  return invoke<RemoveProviderResult>("remove_provider", {
    configPath,
    providerId,
  });
}

/** Enable one model entry in the config (flips `disabled` back to false). */
export async function enableModel(
  configPath: string,
  providerId: string,
  modelId: string,
): Promise<void> {
  if (!isTauri()) return;
  await invoke("enable_model", { configPath, providerId, modelId });
}

/** Disable one model in the config (writes `disabled: true`). */
export async function disableModel(
  configPath: string,
  providerId: string,
  modelId: string,
): Promise<void> {
  if (!isTauri()) return;
  await invoke("disable_model", { configPath, providerId, modelId });
}

/** Delete one model entry from the config entirely. */
export async function removeModel(
  configPath: string,
  providerId: string,
  modelId: string,
): Promise<boolean> {
  if (!isTauri()) return false;
  return invoke<boolean>("remove_model", { configPath, providerId, modelId });
}

/** Delete several model entries of one provider in a single config write. */
export async function removeModels(
  configPath: string,
  providerId: string,
  modelIds: string[],
): Promise<number> {
  if (!isTauri()) return 0;
  return invoke<number>("remove_models", { configPath, providerId, modelIds });
}

/** Batch-import Overview candidates; free flagship candidates auto-activate. */
export async function importCandidates(
  targets: CandidateImportTarget[],
): Promise<CandidateImportOutcome> {
  if (!isTauri()) {
    return { importedKeys: [], autoActivatedKeys: [] };
  }
  return invoke<CandidateImportOutcome>("import_candidates", { targets });
}

/** Clear the auto-activated pending highlight for one candidate after View. */
export async function reviewCandidate(
  configPath: string,
  key: string,
): Promise<boolean> {
  if (!isTauri()) return false;
  return invoke<boolean>("review_candidate", { configPath, key });
}

export async function setModelSelection(
  configPath: string,
  providerId: string,
  enabled: string[],
): Promise<number> {
  if (!isTauri()) return 0;
  return invoke<number>("set_model_selection", { configPath, providerId, enabled });
}

export async function syncProviderCatalog(
  configPath: string,
  providerId: string,
): Promise<number> {
  if (!isTauri()) return 0;
  return invoke<number>("sync_provider_catalog", {
    configPath,
    providerId,
  });
}

export async function saveModelSelection(
  configPath: string,
  providerId: string,
  enabled: string[],
): Promise<number> {
  if (!isTauri()) return 0;
  return invoke<number>("save_model_selection", {
    configPath,
    providerId,
    enabled,
  });
}

export async function hideUnselectedModels(
  configPath: string,
  providerId: string,
): Promise<number> {
  if (!isTauri()) return 0;
  return invoke<number>("hide_unselected_models", {
    configPath,
    providerId,
  });
}

export async function readConfigSections(
  path: string,
  keys: string[],
): Promise<Record<string, unknown>> {
  if (!isTauri()) return {};
  return invoke<Record<string, unknown>>("read_config_sections", { path, keys });
}

export async function writeConfigSection(
  path: string,
  key: string,
  value: unknown,
): Promise<{ path: string; hash: string }> {
  if (!isTauri()) return { path, hash: "mock" };
  return invoke<{ path: string; hash: string }>("write_config_section", {
    path,
    key,
    value,
  });
}

export async function reorderProviders(
  configPath: string,
  orderedIds: string[],
): Promise<number> {
  if (!isTauri()) {
    const config = findMockConfig(configPath);
    if (config) {
      const byId = new Map(config.providers.map((provider) => [provider.id, provider]));
      orderedIds.forEach((id, index) => {
        const provider = byId.get(id);
        if (!provider) return;
        const base = stripMockOrderPrefix(provider.name ?? "") || id;
        provider.name = `${String(index + 1).padStart(2, "0")} | ${base}`;
      });
    }
    return orderedIds.length;
  }
  return invoke<number>("reorder_providers", { configPath, orderedIds });
}

export async function reorderModels(
  configPath: string,
  providerId: string,
  orderedIds: string[],
): Promise<number> {
  if (!isTauri()) {
    const provider = findMockConfig(configPath)?.providers.find(
      (candidate) => candidate.id === providerId,
    );
    if (provider) {
      const byId = new Map(provider.models.map((model) => [model.id, model]));
      const next: typeof provider.models = [];
      for (const id of orderedIds) {
        const model = byId.get(id);
        if (model) {
          next.push(model);
          byId.delete(id);
        }
      }
      byId.forEach((model) => next.push(model));
      provider.models = next;
    }
    return orderedIds.length;
  }
  return invoke<number>("reorder_models", { configPath, providerId, orderedIds });
}

// ---------- task-based evaluation (eval bank) ----------

export async function getEvalBank(): Promise<EvalBankView> {
  if (!isTauri()) {
    return { summary: mockEvalSummary("bundled"), categories: [], judgeTypes: [], judgeConfigured: false };
  }
  return invoke<EvalBankView>("get_eval_bank");
}

export async function importEvalBank(path: string): Promise<EvalBankView> {
  if (!isTauri()) {
    return { summary: mockEvalSummary("imported"), categories: [], judgeTypes: [], judgeConfigured: false };
  }
  const summary = await invoke<EvalBankSummary>("import_eval_bank", { path });
  return { ...(await getEvalBank()), summary };
}

export async function listEvalRuns(): Promise<EvalRun[]> {
  if (!isTauri()) return [];
  return invoke<EvalRun[]>("list_eval_runs");
}

/** Delete one stored report; resolves with the remaining history. */
export async function deleteEvalRun(id: string): Promise<EvalRun[]> {
  if (!isTauri()) return [];
  return invoke<EvalRun[]>("delete_eval_run", { id });
}

/** 中止当前评测；没有在跑的任务时返回 false。 */
export async function abortEval(): Promise<boolean> {
  if (!isTauri()) return false;
  return invoke<boolean>("abort_eval");
}

export async function runEval(args: {
  configPath: string;
  providerId: string;
  modelKey: string;
  profile: "smoke" | "full";
  categories?: string[];
  judgeProvider?: string | null;
  judgeModel?: string | null;
  concurrency?: number;
  timeoutSecs?: number;
}): Promise<EvalRun> {
  if (!isTauri()) throw new Error("评测需要在桌面应用中运行");
  return invoke<EvalRun>("run_eval", {
    configPath: args.configPath,
    providerId: args.providerId,
    modelKey: args.modelKey,
    profile: args.profile,
    categories: args.categories ?? [],
    judgeProvider: args.judgeProvider ?? null,
    judgeModel: args.judgeModel ?? null,
    concurrency: args.concurrency ?? 2,
    timeoutSecs: args.timeoutSecs ?? 60,
  });
}

const MOCK_JUDGE_TYPES: Record<string, number> = {};
MOCK_JUDGE_TYPES["math"] = 57;
MOCK_JUDGE_TYPES["safety"] = 21;
MOCK_JUDGE_TYPES["agent"] = 20;
MOCK_JUDGE_TYPES["rubric"] = 19;
MOCK_JUDGE_TYPES["choice"] = 18;
MOCK_JUDGE_TYPES["code"] = 16;
MOCK_JUDGE_TYPES["constraint"] = 15;
MOCK_JUDGE_TYPES["exact"] = 11;
MOCK_JUDGE_TYPES["sql"] = 4;

const MOCK_CATEGORY_ROWS: Array<[string, string, number, number]> = [
  ["C1", "知识问答", 10, 20],
  ["C2", "数学与逻辑", 10, 20],
  ["C3", "代码能力", 5, 20],
  ["C4", "专家级难题", 10, 20],
  ["C5", "多模态理解", 20, 20],
  ["C6", "指令遵循", 15, 20],
  ["C7", "长上下文", 10, 20],
  ["C8", "Agent 工具", 5, 20],
  ["C9", "安全与真实性", 15, 21],
];

function mockEvalSummary(source: "bundled" | "imported"): EvalBankSummary {
  return {
    version: 1,
    updated: null,
    source,
    total: MOCK_CATEGORY_ROWS.reduce((sum, row) => sum + row[3], 0),
    materials: 20,
    categories: MOCK_CATEGORY_ROWS.map(([id, name, weight, total]) => ({
      id,
      name,
      weight,
      total,
    })),
    judgeTypes: MOCK_JUDGE_TYPES,
  };
}
