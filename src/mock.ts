import type {
  ConfigSummary,
  ModelSummary,
  Preset,
  ProbeResult,
  ProviderSummary,
  SchemaReport,
  Warning,
} from "./types";

const now = Date.now();

function model(over: Partial<ModelSummary> & { id: string }): ModelSummary {
  return {
    modelId: null,
    name: null,
    context: null,
    output: null,
    inputModalities: ["text"],
    tools: true,
    reasoning: false,
    temperature: true,
    costInput: 0,
    costCacheRead: null,
    costOutput: 0,
    disabled: false,
    ...over,
  };
}

function provider(
  over: Partial<ProviderSummary> & { id: string; models: ModelSummary[] },
): ProviderSummary {
  const enabled = over.models.filter((m) => !m.disabled).length;
  return {
    name: null,
    package: "@opencode/ai/providers/openai-compatible",
    npm: null,
    baseUrl: null,
    auth: "env-ref",
    authHint: "env",
    authRef: null,
    authOk: null,
    modelCount: over.models.length,
    enabledModelCount: enabled,
    headersCount: 0,
    rawKeys: ["name", "package", "settings", "models"],
    ...over,
  };
}

function warning(
  level: Warning["level"],
  code: string,
  message: string,
  subject?: string,
): Warning {
  return { level, code, message, subject: subject ?? null };
}

const openrouterModels: ModelSummary[] = [
  model({
    id: "anthropic/claude-sonnet-5-5",
    name: "Claude Sonnet 5.5",
    context: 1_000_000,
    output: 128_000,
    inputModalities: ["text", "image"],
    reasoning: true,
    costInput: 3,
    costCacheRead: null,
    costOutput: 15,
  }),
  model({
    id: "openai/gpt-6.2-sol",
    name: "GPT-6.2 Sol",
    context: 1_050_000,
    output: 128_000,
    inputModalities: ["text", "image"],
    reasoning: true,
    costInput: 2,
    costCacheRead: null,
    costOutput: 10,
  }),
  model({
    id: "google/gemini-4-carbon",
    name: "Gemini 4 Carbon",
    context: 1_048_576,
    output: 65_536,
    inputModalities: ["text", "image", "video"],
    reasoning: true,
    costInput: 2,
    costCacheRead: null,
    costOutput: 10,
  }),
  model({
    id: "qwen/qwen3.8-coder",
    name: "Qwen3.8 Coder",
    context: 262_144,
    output: 32_768,
    costInput: 0.3,
    costCacheRead: null,
    costOutput: 1.2,
  }),
  model({
    id: "aion-labs/aion-3.5",
    name: "Aion 3.5",
    context: 200_000,
    output: 8_000,
    disabled: true,
  }),
];

const nousModels: ModelSummary[] = [
  model({
    id: "meituan/longcat-2.5:free",
    name: "LongCat 2.5",
    context: 1_000_000,
    output: 262_144,
    costInput: 0,
    costCacheRead: null,
    costOutput: 0,
  }),
  model({
    id: "stepfun/step-3.7-flash:free",
    name: "Step 3.7 Flash",
    context: 262_144,
    output: 230_400,
    reasoning: true,
    costInput: 0,
    costCacheRead: null,
    costOutput: 0,
  }),
  model({
    id: "upstage/solar-mini4:free",
    name: "Solar Mini 4",
    context: 524_288,
    output: 131_072,
    costInput: 0,
    costCacheRead: null,
    costOutput: 0,
  }),
];

const localModels: ModelSummary[] = [
  model({
    id: "qwen3-coder-30b",
    name: "Qwen3 Coder 30B",
    context: 131_072,
    output: 32_768,
    tools: true,
    reasoning: false,
  }),
  model({
    id: "gemma-4-26b",
    name: "Gemma 4 26B",
    context: 262_144,
    output: 32_768,
    tools: false,
  }),
];

const globalConfig: ConfigSummary = {
  file: {
    path: "/Users/resty/.config/opencode/opencode.jsonc",
    scope: "global",
    exists: true,
    format: "jsonc",
    modifiedMs: now - 1000 * 60 * 42,
    size: 63_745,
  },
  schema: "https://opencode.ai/config.json",
  schemaVersion: "v2",
  defaultModel: "opencode/deepseek-v4.1-flash-free",
  providers: [
    provider({
      id: "openrouter",
      name: "openrouter |免费|RPD:1000|RPM:20|",
      baseUrl: "https://openrouter.ai/api/v1",
      auth: "file-ref",
      authHint: "settings.apiKey",
      authRef: "~/.config/ai/keys/OPENROUTER_API_KEY",
      authOk: true,
      headersCount: 2,
      models: openrouterModels,
      rawKeys: ["name", "package", "settings", "headers", "models"],
    }),
    provider({
      id: "nous",
      name: "nous |免费|5h:2100次|RPM:50|",
      baseUrl: "https://inference-api.nousresearch.com/v1",
      auth: "file-ref",
      authHint: "settings.apiKey",
      authRef: "~/.config/ai/keys/NOUS_API_KEY",
      authOk: true,
      models: nousModels,
    }),
    provider({
      id: "lmstudio",
      name: "LM Studio (local)",
      baseUrl: "http://127.0.0.1:1234/v1",
      auth: "none",
      authHint: null,
      authRef: null,
      authOk: null,
      models: localModels,
      rawKeys: ["name", "settings", "models"],
    }),
  ],
  warnings: [
    warning(
      "warn",
      "plaintext-key",
      "provider `lmstudio` 的 settings.apiKey 看起来是明文（值已隐藏）。",
      "lmstudio",
    ),
    warning(
      "info",
      "provider-no-models",
      "provider `empty` 没有 models。",
      "empty",
    ),
  ],
  stats: {
    providerCount: 3,
    modelCount: 10,
    enabledModelCount: 9,
    disabledModelCount: 1,
  },
  parseError: null,
};

const projectConfig: ConfigSummary = {
  file: {
    path: "/Users/resty/code/acme/opencode.json",
    scope: "project",
    exists: true,
    format: "json",
    modifiedMs: now - 1000 * 60 * 60 * 26,
    size: 2_418,
  },
  schema: "https://opencode.ai/config.json",
  schemaVersion: "v2",
  defaultModel: "openrouter/anthropic/claude-sonnet-5-5",
  providers: [
    provider({
      id: "openrouter",
      name: "Acme · OpenRouter",
      baseUrl: "https://openrouter.ai/api/v1",
      auth: "env-ref",
      authHint: "env",
      authRef: "OPENROUTER_API_KEY",
      authOk: true,
      models: [
        model({
          id: "anthropic/claude-sonnet-5-5",
          name: "Claude Sonnet 5.5",
          context: 1_000_000,
          output: 128_000,
          reasoning: true,
          inputModalities: ["text", "image"],
          costInput: 3,
          costCacheRead: null,
          costOutput: 15,
        }),
        model({
          id: "qwen/qwen3.8-coder",
          name: "Qwen3.8 Coder",
          context: 262_144,
          output: 32_768,
          costInput: 0.3,
          costCacheRead: null,
          costOutput: 1.2,
        }),
      ],
    }),
  ],
  warnings: [],
  stats: {
    providerCount: 1,
    modelCount: 2,
    enabledModelCount: 2,
    disabledModelCount: 0,
  },
  parseError: null,
};

export function mockConfigs(projectDir: string | null): ConfigSummary[] {
  if (typeof window !== "undefined" && window.location.search.includes("empty=1")) {
    return [];
  }
  if (!projectDir) return [globalConfig];
  return [projectConfig, globalConfig];
}

export const mockPresets: Preset[] = [
  {
    id: "opencode",
    name: "OpenCode Console",
    baseUrl: "https://opencode.ai/inference/openai/v1",
    package: "@opencode/ai/providers/openai-compatible",
    env: "OPENCODE_API_KEY",
    authStyle: "openai",
    category: "aggregator",
    docs: "https://opencode.ai/console",
    note: "OpenCode Console（按量）。",
    native: false,
    custom: false,
  },
  {
    id: "opencode-go",
    name: "OpenCode Go",
    baseUrl: "https://opencode.ai/inference/go/openai/v1",
    package: "@opencode/ai/providers/openai-compatible",
    env: "OPENCODE_API_KEY",
    authStyle: "openai",
    category: "aggregator",
    docs: "https://opencode.ai/console",
    note: "OpenCode Go（订阅）。",
    native: false,
    custom: false,
  },
  {
    id: "openrouter",
    name: "OpenRouter",
    baseUrl: "https://openrouter.ai/api/v1",
    package: "@opencode/ai/providers/openai-compatible",
    env: "OPENROUTER_API_KEY",
    authStyle: "openai",
    category: "aggregator",
    docs: "https://openrouter.ai/docs",
    note: "聚合 300+ 模型，支持免费模型。",
    native: false,
    custom: false,
  },
  {
    id: "deepseek",
    name: "DeepSeek",
    baseUrl: "https://api.deepseek.com/v1",
    package: "@opencode/ai/providers/openai-compatible",
    env: "DEEPSEEK_API_KEY",
    authStyle: "openai",
    category: "lab",
    docs: "https://api-docs.deepseek.com",
    note: "OpenAI 兼容，性价比高。",
    native: false,
    custom: false,
  },
  {
    id: "groq",
    name: "Groq",
    baseUrl: "https://api.groq.com/openai/v1",
    package: "@opencode/ai/providers/openai-compatible",
    env: "GROQ_API_KEY",
    authStyle: "openai",
    category: "cloud",
    docs: "https://console.groq.com/docs",
    note: "低延迟推理。",
    native: false,
    custom: false,
  },
  {
    id: "siliconflow",
    name: "SiliconFlow",
    baseUrl: "https://api.siliconflow.cn/v1",
    package: "@opencode/ai/providers/openai-compatible",
    env: "SILICONFLOW_API_KEY",
    authStyle: "openai",
    category: "cn",
    docs: "https://docs.siliconflow.cn",
    note: "国内聚合，含免费模型。",
    native: false,
    custom: false,
  },
  {
    id: "anthropic",
    name: "Anthropic",
    baseUrl: "https://api.anthropic.com/v1",
    package: "@opencode/ai/providers/anthropic",
    env: "ANTHROPIC_API_KEY",
    authStyle: "anthropic",
    category: "lab",
    docs: "https://docs.anthropic.com",
    note: "原生协议；OpenCode 内置目录已支持。",
    native: true,
    custom: false,
  },
  {
    id: "ollama",
    name: "Ollama",
    baseUrl: "http://127.0.0.1:11434/v1",
    package: "@opencode/ai/providers/openai-compatible",
    env: "",
    authStyle: "none",
    category: "local",
    docs: "https://ollama.com",
    note: "本地，无需密钥。",
    native: false,
    custom: false,
  },
];

export async function mockProbe(mode: "models" | "chat"): Promise<ProbeResult> {
  await new Promise((resolve) => setTimeout(resolve, 650));
  return {
    ok: true,
    mode,
    endpoint: mode === "chat" ? "https://example.test/v1/chat/completions" : "https://example.test/v1/models",
    status: 200,
    latencyMs: 428,
    modelCount: mode === "models" ? 42 : null,
    sample:
      mode === "models"
        ? ["claude-sonnet-5-5", "gpt-6.2-sol", "gemini-4-carbon"]
        : [],
    message: mode === "chat" ? "pong" : null,
    error: null,
    authSource: "mock",
  };
}

export const mockSchemaReport: SchemaReport = {
  ok: true,
  source: "cache",
  fetchedAt: now,
  errorCount: 0,
  errors: [],
  note: "浏览器预览模式：未执行真实 schema 校验。",
};

function toCatalogModel(providerId: string, model: ModelSummary): import("./types").CatalogModel {
  return {
    key: `${providerId}/${model.id}`,
    provider: providerId,
    modelId: model.modelId ?? model.id,
    name: model.name,
    context: model.context,
    output: model.output,
    costInput: model.costInput,
    costCacheRead: null,
    costOutput: model.costOutput,
    inputModalities: model.inputModalities,
    tools: model.tools,
    reasoning: model.reasoning,
    disabled: model.disabled,
    status: "unknown",
    lastError: null,
    lastSeen: null,
    source: "config",
  };
}

export const mockCatalog: import("./types").Catalog = {
  updatedAt: now,
  models: globalConfig.providers.flatMap((provider) =>
    provider.models.map((model) => toCatalogModel(provider.id, model)),
  ),
};

export const mockScores: import("./types").ScoredModel[] = [
  {
    key: "openrouter/anthropic/claude-sonnet-5-5",
    provider: "openrouter",
    modelId: "anthropic/claude-sonnet-5-5",
    name: "Claude Sonnet 5.5",
    context: 1_000_000,
    output: 128_000,
    costInput: 3,
    costCacheRead: null,
    costOutput: 15,
    disabled: false,
    score: {
      capability: 88.4,
      operational: 81.2,
      total: 85.5,
      quota: 100,
      context: 95,
      speed: 60,
      stability: 85,
      tier: "A",
      confidence: "high",
      how: "exact",
      anchor: "claude-sonnet-5-5",
      factor: null,
      note: "旗舰同款",
      ability: { dims: { 编程: 5, 设计: 4, 推理: 5, 长文: 4, 文档: 4, 分析: 5 }, strengths: ["编程", "推理"], confidence: "measured", basis: "示例数据" },
      status: "ok",
      statusNote: null,
      selectable: true,
      contributions: [
        { name: "aa", raw: 91, normalized: 91, weight: 0.35, contribution: 31.9 },
        { name: "swe", raw: 86, normalized: 86, weight: 0.25, contribution: 21.5 },
        { name: "tb", raw: 90, normalized: 90, weight: 0.2, contribution: 18 },
        { name: "quota", raw: null, normalized: 100, weight: 0.45, contribution: 45 },
        { name: "context", raw: 1_000_000, normalized: 95, weight: 0.25, contribution: 23.8 },
      ],
    },
  },
  {
    key: "openrouter/qwen/qwen3.8-coder",
    provider: "openrouter",
    modelId: "qwen/qwen3.8-coder",
    name: "Qwen3.8 Coder",
    context: 262_144,
    output: 32_768,
    costInput: 0.3,
    costCacheRead: null,
    costOutput: 1.2,
    disabled: false,
    score: {
      capability: 74.2,
      operational: 78.4,
      total: 75.9,
      quota: 100,
      context: 75,
      speed: 70,
      stability: 85,
      tier: "B",
      confidence: "low",
      how: "proxy",
      anchor: "qwen3.8",
      factor: 0.92,
      note: "同族代理",
      ability: null,
      status: "ok",
      statusNote: null,
      selectable: true,
      contributions: [
        { name: "swe", raw: 80, normalized: 80, weight: 0.25, contribution: 20 },
        { name: "tb", raw: 78, normalized: 78, weight: 0.2, contribution: 15.6 },
      ],
    },
  },
];

export const mockPipelines: import("./types").PipelineStore = {
  active: "default",
  pipelines: [
    {
      id: "default",
      name: "默认策略",
      primary: "openrouter/anthropic/claude-sonnet-5-5",
      fallback: ["openrouter/qwen/qwen3.8-coder"],
      roles: {},
      updatedAt: now,
    },
  ],
};

export const mockSettings: import("./types").Settings = {
  language: "zh",
  theme: "light",
  autostart: false,
  startHidden: false,
  closeToTray: true,
  showTray: true,
  notifications: true,
  toastMs: 2000,
  projectDir: null,
  gateway: {
    port: 4010,
    bind: "127.0.0.1",
    token: "mock-token",
    autostart: false,
    allowAnonymous: true,
    requestLog: true,
    promptLog: false,
    retry: 1,
    connectTimeoutSecs: 8,
    timeoutSecs: 120,
    breakerThreshold: 5,
    breakerCooldownSecs: 30,
  },
  writeback: { scope: "global", backups: 20, verify: true, autoApply: false },
  scoring: { showLowConfidence: false, showInferred: true, decay: true },
  lifecycle: {
    scanEnabled: true,
    scanIntervalHours: 6,
    confirmMisses: 2,
    autoDisable: false,
    autoAdd: true,
    autoEnable: "free",
  },
};

export const mockAppPaths: import("./types").AppPaths = {
  dataDir: "~/Library/Application Support/io.github.resty.relay",
  cacheDir: "~/Library/Caches/relay",
  settingsFile: "~/Library/Application Support/io.github.resty.relay/settings.json",
  catalogFile: "~/Library/Application Support/io.github.resty.relay/catalog.json",
  scoresFile: "~/Library/Application Support/io.github.resty.relay/scores.json",
  pipelinesFile: "~/Library/Application Support/io.github.resty.relay/pipelines.json",
  snapshotsDir: "~/Library/Application Support/io.github.resty.relay/snapshots",
};


export const mockModelAvailability: import("./types").ModelAvailabilityReport = {
  checkedAt: Math.floor(Date.now() / 1000) - 3600,
  providers: [
    {
      configPath: globalConfig.file.path,
      scope: "global",
      provider: "openrouter",
      source: "endpoint",
      upstreamCount: 120,
      checked: 2,
      missing: [
        {
          model: "qwen/qwen3.8-coder",
          upstreamId: "qwen/qwen3.8-coder",
          name: "Qwen3.8 Coder",
          reason: "endpoint",
          lifecycle: "delisted",
          confirmations: 2,
          missingSince: Math.floor(Date.now() / 1000) - 7200,
          replacement: "qwen/qwen3.9-coder",
          severity: "P0",
        },
      ],
      error: null,
    },
  ],
  chainIssues: [],
  candidates: [
    {
      key: "anthropic/claude-opus-5",
      provider: "anthropic",
      modelId: "claude-opus-5",
      name: "Claude Opus 5",
      tier: "flagship",
      context: 200000,
      output: 64000,
      costInput: 15,
      costOutput: 75,
      tools: true,
      firstSeen: Math.floor(Date.now() / 1000) - 3600,
      enabled: false,
    },
  ],
  autoDisabled: [],
};

export const mockEnvironment: import("./types").EnvironmentReport = {
  os: "macos",
  arch: "arm64",
  osLabel: "macOS",
  shell: "/bin/zsh",
  opencode: { path: "~/.opencode/bin/opencode", version: "2.3.2" },
  installCommand: "curl -fsSL https://opencode.ai/v2/install | bash",
  installKind: "shell",
  configPath: "~/.config/opencode/opencode.jsonc",
  configExists: true,
  configFlavor: "v2",
  recommendedFlavor: "v2",
  upgradeAvailable: false,
  configIncompatible: false,
  previousVersion: null,
  versionChanged: false,
  configCreated: false,
  configRepaired: false,
  notes: [],
};
