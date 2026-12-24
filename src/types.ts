export type Scope = "global" | "project" | "env";
export type FileFormat = "json" | "jsonc";
export type SchemaVersion = "v1" | "v2" | "unknown";
export type WarningLevel = "info" | "warn" | "error";
export type AuthKind =
  | "none"
  | "vault"
  | "file-ref"
  | "env-ref"
  | "plain"
  | "header";

export interface ConfigFile {
  path: string;
  scope: Scope;
  exists: boolean;
  format: FileFormat;
  modifiedMs: number | null;
  size: number;
}

export interface Stats {
  providerCount: number;
  modelCount: number;
  enabledModelCount: number;
  disabledModelCount: number;
}

export interface Warning {
  level: WarningLevel;
  code: string;
  message: string;
  subject: string | null;
}

export interface ModelRelayRetest {
  status: "usable" | "unusable" | "inconclusive";
  httpStatus: number | null;
  latencyMs: number;
  attempts: number;
  detail: string | null;
  listed: boolean | null;
  origin: "enabled" | "new";
  checkedAt: number;
}

export interface ModelRelayMeta {
  delisted?: boolean;
  autoImported?: boolean;
  newModel?: boolean;
  billing?: "free" | "paid" | string;
  retest?: ModelRelayRetest | null;
}

export interface ModelSummary {
  id: string;
  modelId: string | null;
  name: string | null;
  context: number | null;
  output: number | null;
  inputModalities: string[];
  tools: boolean | null;
  reasoning: boolean | null;
  temperature: boolean | null;
  costInput: number | null;
  costOutput: number | null;
  costCacheRead: number | null;
  disabled: boolean;
  relay?: ModelRelayMeta | null;
}

export interface ProviderSummary {
  id: string;
  name: string | null;
  package: string | null;
  npm: string | null;
  baseUrl: string | null;
  auth: AuthKind;
  authHint: string | null;
  authRef: string | null;
  authOk: boolean | null;
  modelCount: number;
  enabledModelCount: number;
  headersCount: number;
  rawKeys: string[];
  models: ModelSummary[];
}

export interface ConfigSummary {
  file: ConfigFile;
  schema: string | null;
  schemaVersion: SchemaVersion;
  defaultModel: string | null;
  providers: ProviderSummary[];
  warnings: Warning[];
  stats: Stats;
  parseError: string | null;
}

export interface Preset {
  id: string;
  name: string;
  baseUrl: string;
  package: string;
  env: string;
  authStyle: "openai" | "anthropic" | "google" | "none";
  category: "aggregator" | "lab" | "cloud" | "local" | "cn";
  docs: string;
  note: string;
  native: boolean;
  custom: boolean;
}

export interface ProbeResult {
  ok: boolean;
  mode: "models" | "chat";
  endpoint: string;
  status: number | null;
  latencyMs: number;
  modelCount: number | null;
  sample: string[];
  models?: string[];
  message: string | null;
  error: string | null;
  authSource: string;
}

export interface FreeModelCheck {
  modelId: string;
  status: "ok" | "billed" | "dead" | "unknown" | "error";
  cost: number | null;
  httpStatus: number | null;
  latencyMs: number;
  detail: string | null;
}

export interface FreeModelReport {
  providerId: string;
  endpoint: string;
  authSource: string;
  checked: number;
  free: string[];
  billed: FreeModelCheck[];
  dead: FreeModelCheck[];
  unknown: FreeModelCheck[];
  errors: FreeModelCheck[];
  verifiedFree: string[];
  skipped?: number;
  durationMs: number;
}

export interface FreeCheckEvent {
  configPath: string;
  providerId: string;
  done: number;
  total: number;
  lastModel: string | null;
  lastStatus: string | null;
  finished: boolean;
  cancelled: boolean;
  error: string | null;
  report: FreeModelReport | null;
}

export interface ProviderRetestReport {
  configPath: string;
  providerId: string;
  endpoint: string;
  authSource: string;
  checkedAt: number;
  durationMs: number;
  total: number;
  tested: number;
  usable: number;
  unusable: number;
  inconclusive: number;
  freeModels: string[];
  modelsOk: boolean;
  modelsCount: number | null;
  modelsError: string | null;
  newModels: string[];
  keptModels: number;
  delistedModels: string[];
  recoveredModels: string[];
  modelsSynced: boolean;
  addedModels: number;
  syncError: string | null;
  waitedForGuard: boolean;
}

export interface ProviderRetestEvent {
  configPath: string;
  providerId: string;
  phase: string;
  done: number;
  total: number;
  finished: boolean;
  error: string | null;
  report: ProviderRetestReport | null;
}

export interface ProviderRetestSnapshot {
  running: boolean;
  jobId: string | null;
  progress: { phase: string; done: number; total: number } | null;
  report: ProviderRetestReport | null;
}

export interface SchemaIssue {
  path: string;
  message: string;
}

export interface SchemaReport {
  ok: boolean;
  source: "network" | "cache" | "none";
  fetchedAt: number | null;
  errorCount: number;
  errors: SchemaIssue[];
  note: string | null;
}

export type Page =
  | "overview"
  | "providers"
  | "models"
  | "policy"
  | "diagnostics"
  | "agents"
  | "skills"
  | "mcp"
  | "plugins"
  | "advanced"
  | "settings";

// ---------- M2: catalog & scoring ----------

export interface CatalogModel {
  key: string;
  provider: string;
  modelId: string;
  name: string | null;
  context: number | null;
  output: number | null;
  costInput: number | null;
  costOutput: number | null;
  costCacheRead: number | null;
  inputModalities: string[];
  tools: boolean | null;
  reasoning: boolean | null;
  disabled: boolean;
  status: "unknown" | "available" | "unavailable" | string;
  lastError: string | null;
  lastSeen: number | null;
  source: "config" | "sync" | string;
  /** unknown | candidate | available | suspect | delisted | archived */
  lifecycle?: string;
  missingSince?: number | null;
  confirmations?: number;
  lastChecked?: number | null;
  /** endpoint | catalog | runtime */
  evidence?: string | null;
  replacement?: string | null;
  firstSeen?: number | null;
  /** flagship | standard | small */
  tier?: string | null;
  /** Batch-import auto activation awaiting View. */
  autoImported?: boolean;
}

export interface Catalog {
  updatedAt: number | null;
  models: CatalogModel[];
}

// ---------- daily model availability check ----------

export interface MissingModel {
  /** 配置里的模型 key，禁用时用它。 */
  model: string;
  /** 上游实际 model id（可能来自 modelID）。 */
  upstreamId: string;
  name: string | null;
  /** endpoint：厂商 /models 没返回；catalog：models.dev 目录没有。 */
  reason: "endpoint" | "catalog" | string;
  /** suspect | delisted */
  lifecycle?: string;
  confirmations?: number;
  missingSince?: number | null;
  /** 疑似继任/更名（provider/model）。 */
  replacement?: string | null;
  /** P0（默认模型/链路首步）| P1（链路中间）| P2（不在链路） */
  severity?: string;
}

export interface ProviderAvailability {
  configPath: string;
  scope: Scope;
  provider: string;
  source: "endpoint" | "catalog" | string;
  upstreamCount: number;
  checked: number;
  missing: MissingModel[];
  /** 探测失败原因；有值时 missing 为空。 */
  error: string | null;
}

export interface NewCandidate {
  key: string;
  provider: string;
  modelId: string;
  name: string | null;
  tier: "flagship" | "standard" | "small" | string;
  context: number | null;
  output: number | null;
  costInput: number | null;
  costOutput: number | null;
  tools: boolean | null;
  firstSeen: number | null;
  enabled: boolean;
  /** Batch-import auto activation pending a click on View. */
  autoImported?: boolean;
}

export interface CandidateImportTarget {
  configPath: string;
  provider: string;
  modelId: string;
  key: string;
}

export interface CandidateImportOutcome {
  importedKeys: string[];
  autoActivatedKeys: string[];
}

export interface ChainIssue {
  chainId: string;
  chainName: string;
  step: string;
  reason: "missing" | "disabled" | "delisted" | "suspect" | "archived" | string;
}

export interface ModelAvailabilityReport {
  checkedAt: number | null;
  providers: ProviderAvailability[];
  /** 链路里引用但当前不可路由的步骤。 */
  chainIssues?: ChainIssue[];
  /** 新模型候选池（已自动写入配置、默认禁用）。 */
  candidates?: NewCandidate[];
  /** 本次自动禁用的模型 key。 */
  autoDisabled?: string[];
  /** 本次从 suspect/delisted 恢复的模型 key。 */
  recovered?: string[];
}

export interface SyncOutcome {
  provider: string;
  fetched: number;
  added: number;
  available: number;
  error: string | null;
}

export interface Contribution {
  name: string;
  raw: number | null;
  normalized: number | null;
  weight: number;
  contribution: number;
}

export interface Ability {
  dims: Record<string, number>;
  strengths: string[];
  confidence: string | null;
  basis: string | null;
}

export interface ScoreDetail {
  capability: number | null;
  operational: number;
  total: number | null;
  quota: number;
  context: number;
  speed: number;
  stability: number;
  tier: "A" | "B" | "C" | string;
  confidence: "high" | "low" | "none" | string;
  how: "exact" | "proxy" | "none" | string;
  anchor: string | null;
  factor: number | null;
  note: string | null;
  ability: Ability | null;
  status: string;
  statusNote: string | null;
  selectable: boolean;
  contributions: Contribution[];
}

export interface ScoredModel {
  key: string;
  provider: string;
  modelId: string;
  name: string | null;
  context: number | null;
  output: number | null;
  costInput: number | null;
  costOutput: number | null;
  costCacheRead: number | null;
  disabled: boolean;
  score: ScoreDetail;
}

export interface Recommendation {
  key: string;
  provider: string;
  modelId: string;
  total: number | null;
  operational: number;
  tier: string;
  confidence: string;
  reason: string;
}

export interface ImportReport {
  dir: string;
  anchors: number;
  proxies: number;
  vendors: number;
  measured: number;
  overrides: number;
  ability: number;
  throughput: number;
  providerStatus: number;
  modelStatus: number;
  updated: string | null;
}

export interface Weights {
  aa: number;
  swe: number;
  tb: number;
  lcb: number;
  eci: number;
  capability: number;
  quota: number;
  context: number;
  speed: number;
  stability: number;
}

export interface ScoreQuestion {
  dimension: string;
  prompt: string;
  check: string | null;
  enabled: boolean;
  note: string | null;
}

export interface MeasuredOutcome {
  modelKey: string;
  ok: boolean;
  ttftMs: number;
  totalMs: number;
  cps: number;
  tokens: number | null;
  sample: string;
  error: string | null;
}

export interface ScorebookSummary {
  source?: string | null;
  questions?: number;
  updated: string | null;
  anchors: number;
  proxies: number;
  vendors: number;
  measured: number;
  overrides: number;
  ability: number;
  throughput: number;
  providerStatus: number;
  modelStatus: number;
}

// ---------- M3: pipelines & writeback ----------

export interface AuditRow {
  provider: string;
  model: string;
  verdict: string;
  http: number | null;
  detail: string | null;
}

export interface AuditReport {
  tested: number;
  ok: number;
  disabled: string[];
  skipped: number;
  rows: AuditRow[];
}

// ---------- request diagnostics (chain gateway runtime log) ----------

export interface DiagEvent {
  ts: number;
  chain: string;
  model: string;
  phase: string;
  ok: boolean;
  reason: string;
  http: number | null;
  detail: string | null;
  latencyMs: number;
}

export interface DiagTotals {
  requests: number;
  attempts: number;
  ok: number;
  stepFailures: number;
  rateLimited: number;
  chainFailures: number;
  affectedModels: number;
}

export interface DiagModelRow {
  model: string;
  provider: string;
  modelId: string;
  total: number;
  ok: number;
  failures: number;
  rateLimited: number;
  unauthorized: number;
  forbidden: number;
  billing: number;
  notFound: number;
  server: number;
  timeout: number;
  network: number;
  breaker: number;
  other: number;
  errorRate: number;
  avgLatencyMs: number | null;
  lastOkAt: number | null;
  lastErrorAt: number | null;
  lastReason: string | null;
  lastDetail: string | null;
  resolved: boolean;
  /** 用户已忽略该问题：不计入统计与快速修复，可在诊断表里恢复。 */
  ignored: boolean;
  /** 忽略来源：model（逐模型忽略）和/或 issue（厂商+问题类型的永久忽略）。 */
  ignoredBy: string[];
  /** 永久忽略命中的问题类型（如 limited），仅 ignoredBy 含 issue 时有值。 */
  ignoredKind: string | null;
}

export interface DiagSummary {
  totals: DiagTotals;
  models: DiagModelRow[];
  since: number | null;
  updated: number | null;
  maxEvents: number;
}

export interface DiagSnapshot {
  summary: DiagSummary;
  events: DiagEvent[];
  totalEvents: number;
}

// ---------- permanent ignores (config warnings / quick-fix issues) ----------

export interface WarningKey {
  path: string;
  code: string;
  subject: string | null;
}

export interface WarningIgnore extends WarningKey {
  ignoredAt: number;
}

export interface IssueKey {
  provider: string;
  kind: string;
}

export interface IssueIgnore extends IssueKey {
  ignoredAt: number;
}

export interface PermanentIgnores {
  warnings: WarningIgnore[];
  issues: IssueIgnore[];
}

export interface AiFreeReport {
  providerId: string;
  judge: string;
  page: string | null;
  checked: number;
  free: string[];
  paid: string[];
  unknown: string[];
  raw: string | null;
}

export interface Chain {
  id: string;
  name: string;
  description: string | null;
  steps: string[];
  preset: boolean;
  updatedAt: number | null;
}

export interface ChainStore {
  active: string;
  chains: Chain[];
}

export interface Pipeline {
  id: string;
  name: string;
  primary: string | null;
  fallback: string[];
  roles: Record<string, string>;
  updatedAt: number | null;
}

export interface PipelineStore {
  active: string;
  pipelines: Pipeline[];
}

export interface WritePreview {
  path: string;
  beforeHash: string;
  diff: string;
  changed: boolean;
  warnings: string[];
  beforeModel: string | null;
  afterModel: string | null;
  selected: string[];
}

export interface WriteResult {
  path: string;
  snapshotId: string;
  afterHash: string;
  changed: boolean;
  warnings: string[];
}

export interface SnapshotMeta {
  id: string;
  path: string;
  createdAt: number;
  hash: string;
  bytes: number;
  reason: string;
  pipeline: string | null;
}

export interface ExportResult {
  path: string;
  bytes: number;
  warnings: string[];
}

// ---------- M5: settings ----------

export interface GatewaySettings {
  port: number;
  bind: string;
  token: string;
  autostart: boolean;
  allowAnonymous: boolean;
  requestLog: boolean;
  promptLog: boolean;
  retry: number;
  connectTimeoutSecs: number;
  timeoutSecs: number;
  breakerThreshold: number;
  breakerCooldownSecs: number;
}

export interface WritebackSettings {
  scope: "global" | "project" | "both" | string;
  backups: number;
  verify: boolean;
  autoApply: boolean;
}

export interface ScoringSettings {
  showLowConfidence: boolean;
  showInferred: boolean;
  decay: boolean;
}

export interface Settings {
  language: "zh" | "en" | string;
  theme: "dark" | "light" | string;
  autostart: boolean;
  startHidden: boolean;
  closeToTray: boolean;
  showTray: boolean;
  notifications: boolean;
  toastMs: number;
  projectDir: string | null;
  gateway: GatewaySettings;
  writeback: WritebackSettings;
  scoring: ScoringSettings;
  lifecycle: LifecycleSettings;
}

/** 模型生命周期与自动发现策略（后端 `settings.lifecycle`）。 */
export interface LifecycleSettings {
  /** 后台周期扫描开关。 */
  scanEnabled: boolean;
  /** 全量扫描间隔（小时，默认 6）。 */
  scanIntervalHours: number;
  /** 连续确认缺失多少次才判定下架（默认 2）。 */
  confirmMisses: number;
  /** 是否自动禁用“endpoint 证据 + 确认达标”的下架模型。 */
  autoDisable: boolean;
  /** 新发现模型是否自动写入配置（一律先禁用）。 */
  autoAdd: boolean;
  /** none | free：免费新模型是否自动启用（付费永不自动启用）。 */
  autoEnable: "none" | "free" | string;
}

export interface AppPaths {
  dataDir: string;
  cacheDir: string;
  settingsFile: string;
  catalogFile: string;
  scoresFile: string;
  pipelinesFile: string;
  snapshotsDir: string;
}

export interface ConfigImportPreview {
  sourcePath: string;
  sourceHash: string;
  sourceBytes: number;
  sourceVersion: SchemaVersion;
  providerCount: number;
  modelCount: number;
  hasInlineSecrets: boolean;
  inlineSecretCount: number;
  targetPath: string;
  targetHash: string;
  targetVersion: SchemaVersion;
  targetBytes: number;
  warnings: string[];
}

export interface ConfigImportAssessment {
  preview: ConfigImportPreview;
  schemaReport: SchemaReport;
}

export interface ConfigImportResult {
  sourcePath: string;
  targetPath: string;
  snapshotId: string;
  importedHash: string;
  bytes: number;
}

export interface ConfigExportResult {
  sourcePath: string;
  outputPath: string;
  sourceHash: string;
  outputHash: string;
  bytes: number;
  redactedSecrets: number;
}

export interface GatewayStats {
  requests: number;
  failures: number;
  fallbacks: number;
  perModel: Record<string, number>;
  lastError: string | null;
}

export interface GatewayStatus {
  running: boolean;
  port: number;
  startedAt: number;
  order: string[];
  stats: GatewayStats;
}

export interface OpencodeInfo {
  path: string;
  version: string | null;
}

export interface EnvironmentReport {
  os: string;
  arch: string;
  osLabel: string;
  shell: string | null;
  opencode: OpencodeInfo | null;
  installCommand: string;
  installKind: "shell" | "npm" | "manual" | string;
  configPath: string;
  configExists: boolean;
  configFlavor: "v1" | "v2" | "unknown" | string;
  recommendedFlavor: "v1" | "v2" | "unknown" | string;
  upgradeAvailable: boolean;
  configIncompatible: boolean;
  previousVersion: string | null;
  versionChanged: boolean;
  configCreated: boolean;
  configRepaired: boolean;
  notes: string[];
}

export interface InstallResult {
  ok: boolean;
  command: string;
  output: string;
  exitCode: number | null;
  error: string | null;
  environment: EnvironmentReport;
}

export interface ProviderDraft {
  id: string;
  name: string;
  baseUrl: string;
  package: string;
  keyFile: string | null;
  authStyle: string;
  model: string | null;
  modelName: string | null;
}

export interface AddProviderResult {
  path: string;
  providerId: string;
  flavor: string;
  hash: string;
}

export interface ConversionPreview {
  path: string;
  currentFlavor: string;
  targetFlavor: string;
  providerCount: number;
  modelCount: number;
  changed: boolean;
  beforeHash: string;
  diff: string;
  warnings: string[];
}

export interface ConversionResult {
  path: string;
  snapshotId: string | null;
  flavor: string;
  hash: string;
  changed: boolean;
  warnings: string[];
}

export interface VaultInfo {
  path: string;
  exists: boolean;
  keyRef: "local" | "legacy" | "none" | "unknown" | string;
  entries: number;
  ok: boolean;
  error: string | null;
}

export interface RemoveProviderResult {
  path: string;
  providerId: string;
  removed: boolean;
  hash: string;
}

export interface CachedProbe {
  checkedAt: number;
  result: ProbeResult;
}

// ---------- task-based evaluation (eval bank) ----------

export interface EvalCategorySummary {
  id: string;
  name: string;
  weight: number;
  total: number;
}

export interface EvalBankSummary {
  version: number;
  updated: string | null;
  /** "bundled" | "imported" */
  source: string;
  total: number;
  materials: number;
  categories: EvalCategorySummary[];
  judgeTypes: Record<string, number>;
}

export interface EvalBankView {
  summary: EvalBankSummary;
  categories: Array<[string, string, number]>;
  judgeTypes: string[];
  /** False when no judge model is configured: rubric/safety scores are 待复核. */
  judgeConfigured?: boolean;
}

export interface EvalGate {
  key: string;
  label: string;
  threshold: number;
  actual: number | null;
  /** "pass" | "fail" | "unscored" */
  status: string;
}

export interface EvalCategoryScore {
  id: string;
  name: string;
  weight: number;
  core: boolean;
  /** 0..100, null when nothing could be scored. */
  score: number | null;
  scored: number;
  total: number;
  na: number;
  review: number;
  error: number;
}

export interface EvalReport {
  weighted: number | null;
  unweighted: number | null;
  /** "A" | "B" | "C" */
  tier: string;
  gates: EvalGate[];
  categories: EvalCategoryScore[];
  /** Percent (0..100) of attempted cases that produced a usable verdict. */
  coverage: number;
  scored: number;
  totalCases: number;
}

export interface EvalCaseVerdict {
  caseNo: string;
  category: string;
  judgeType: string;
  difficulty: string;
  /** "scored" | "needs_review" | "na" | "error" */
  status: string;
  /** 0..1, only for `scored`; null means "not judged", never a zero score. */
  score: number | null;
  detail: string | null;
  latencyMs: number;
  sample: string;
}

export interface EvalRun {
  id: string;
  createdAt: number;
  provider: string;
  model: string;
  profile: string;
  judgeModel: string | null;
  report: EvalReport;
  cases: EvalCaseVerdict[];
}

export interface EvalProgress {
  done: number;
  total: number;
  caseNo: string;
  category: string;
  status: string;
  /** 0..1, null when the case produced no score. */
  score: number | null;
  detail: string;
}
