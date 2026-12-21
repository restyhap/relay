import { useEffect, useMemo, useRef, useState } from "react";
import {
  clearProbeCache,
  confirmAction,
  deleteCustomPreset,
  deleteProviderSecret,
  exportSecretToFile,
  listPresets,
  openExternal,
  probeDraft,
  addProvider,
  probeProvider,
  removeProvider,
  saveCustomPreset,
  saveProviderSecret,
  secretStatus,
  updateProvider,
  vaultIds,
  vaultInfo,
} from "../api";
import { copyText } from "../clipboard";
import { shortPath } from "../format";
import type {
  ConfigSummary,
  Preset,
  ProbeResult,
  ProviderSummary,
} from "../types";
import { Badge } from "./Badge";
import { Modal } from "./Modal";
import { ProbeView } from "./ProbeView";
import { useToast, useToastMessage } from "./Toast";
import { withTimeout } from "../withTimeout";
import { probeFailure } from "../probeFailure";

const CATEGORIES = ["all", "aggregator", "lab", "cloud", "cn"] as const;
const STATUSES = ["all", "configured", "unconfigured"] as const;

type KeyState = "configured" | "unconfigured";

function keyState(entry: { provider: ProviderSummary } | undefined): KeyState {
  if (!entry) return "unconfigured";
  if (entry.provider.authOk === false) return "unconfigured";
  return "configured";
}
const SCOPES = ["all", "cloud", "local"] as const;

function entryFor(
  preset: Preset,
  configured: Map<string, { provider: ProviderSummary; path: string }>,
) {
  return configured.get(preset.id);
}

function stateFor(
  preset: Preset,
  configured: Map<string, { provider: ProviderSummary; path: string }>,
  savedKeys: Set<string>,
): KeyState {
  if (savedKeys.has(preset.id)) return "configured";
  return keyState(entryFor(preset, configured));
}

/**
 * Cloud ordering: configured providers first, then providers with a saved key,
 * then the rest. Catalog order is preserved within each group.
 */
function cloudRank(
  preset: Preset,
  configured: Map<string, { provider: ProviderSummary; path: string }>,
  savedKeys: Set<string>,
): number {
  const entry = entryFor(preset, configured);
  if (entry && entry.provider.authOk !== false) {
    return entry.provider.modelCount > 0 ? 0 : 1;
  }
  if (savedKeys.has(preset.id)) return 2;
  return 3;
}

type AuthStyle = "openai" | "anthropic" | "google" | "none";

const EMPTY_CUSTOM: Preset = {
  id: "",
  name: "",
  baseUrl: "",
  package: "@opencode/ai/providers/openai-compatible",
  env: "",
  authStyle: "openai",
  category: "aggregator",
  docs: "",
  note: "",
  native: false,
  custom: true,
};

export function Presets({
  configs,
  t,
  onApplied,
}: {
  configs: ConfigSummary[];
  t: (k: string) => string;
  onApplied: () => void;
}) {
  const [presets, setPresets] = useState<Preset[]>([]);
  const [query, setQuery] = useState("");
  const [category, setCategory] = useState<(typeof CATEGORIES)[number]>("all");
  const [status, setStatus] = useState<(typeof STATUSES)[number]>("all");
  const [scope, setScope] = useState<(typeof SCOPES)[number]>("all");
  const [selected, setSelected] = useState<Preset | null>(null);
  const [customOpen, setCustomOpen] = useState(false);
  const [savedKeys, setSavedKeys] = useState<Set<string>>(new Set());
  const setError = useToastMessage("danger");

  useEffect(() => {
    let alive = true;
    void listPresets()
      .then((items) => {
        if (alive) setPresets(items);
      })
      .catch((err) => {
        if (alive) setError(err instanceof Error ? err.message : String(err));
      });
    return () => {
      alive = false;
    };
  }, []);

  useEffect(() => {
    let alive = true;
    void vaultIds()
      .then((ids) => {
        if (alive) setSavedKeys(new Set(ids));
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [configs]);

  const configured = useMemo(() => {
    const map = new Map<string, { provider: ProviderSummary; path: string }>();
    for (const config of configs) {
      for (const provider of config.providers) {
        if (!map.has(provider.id)) {
          map.set(provider.id, { provider, path: config.file.path });
        }
      }
    }
    return map;
  }, [configs]);

  const visible = useMemo(() => {
    const q = query.trim().toLowerCase();
    return presets.filter((preset) => {
      const local = preset.category === "local";
      if (scope === "local" && !local) return false;
      if (scope === "cloud" && local) return false;
      if (category !== "all" && preset.category !== category) return false;
      const state = stateFor(preset, configured, savedKeys);
      if (status !== "all" && status !== state) return false;
      if (!q) return true;
      return (
        preset.id.toLowerCase().includes(q) ||
        preset.name.toLowerCase().includes(q) ||
        preset.baseUrl.toLowerCase().includes(q)
      );
    });
  }, [presets, query, category, status, scope, configured, savedKeys]);

  const cloud = visible
    .filter((preset) => preset.category !== "local")
    .sort(
      (a, b) =>
        cloudRank(a, configured, savedKeys) -
        cloudRank(b, configured, savedKeys),
    );
  const local = visible.filter((preset) => preset.category === "local");
  const existingConfig = configs.find(
    (config) => config.file.exists && config.schemaVersion !== "unknown",
  );
  const snippetFlavor: "v1" | "v2" =
    existingConfig?.schemaVersion === "v1" ? "v1" : "v2";
  const selectedEntry = selected ? entryFor(selected, configured) : undefined;

  function renderGrid(items: Preset[]) {
    return (
      <div className="preset-grid">
        {items.map((preset) => {
          const entry = entryFor(preset, configured);
          const state = stateFor(preset, configured, savedKeys);
          const saved = savedKeys.has(preset.id);
          const usableEntry =
            entry && entry.provider.authOk !== false ? entry : undefined;
          return (
            <button
              type="button"
              className={`preset-card ${state === "configured" ? "configured" : ""}`}
              key={preset.id}
              onClick={() => setSelected(preset)}
            >
              <div className="preset-top">
                <span className="preset-name">
                  <span className="preset-name-text">{preset.name}</span>
                </span>
                <span className="preset-top-right">
                  <Badge tone={state === "configured" ? "ok" : "muted"}>
                    {state === "configured"
                      ? t("preset.configured")
                      : t("preset.unconfigured")}
                  </Badge>
                  <span className="link-like">{t("preset.configure")} ›</span>
                </span>
              </div>
              <div className="preset-sub">
                <span className="mono">{preset.id}</span>
                {preset.custom ? (
                  <Badge tone="accent">{t("preset.custom")}</Badge>
                ) : null}
                <span>{t(`preset.cat.${preset.category}`)}</span>
                <span className="preset-meta">
                  {usableEntry
                    ? `${usableEntry.provider.modelCount} ${t("preset.models")}`
                    : saved
                      ? t("preset.keySaved")
                      : preset.authStyle === "none"
                        ? t("preset.noKey")
                        : t("preset.keyFile")}
                </span>
              </div>
            </button>
          );
        })}
      </div>
    );
  }

  return (
    <div className="stack">
      <div className="toolbar">
        <div className="search">
          <span className="search-icon" aria-hidden />
          <input
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            placeholder={t("presets.search")}
            spellCheck={false}
          />
          {query ? (
            <button
              type="button"
              className="search-clear"
              onClick={() => setQuery("")}
              aria-label="clear"
            >
              ×
            </button>
          ) : null}
        </div>
        <div className="segmented">
          {SCOPES.map((item) => (
            <button
              key={item}
              type="button"
              className={scope === item ? "active" : ""}
              onClick={() => setScope(item)}
            >
              {t(`preset.scope.${item}`)}
            </button>
          ))}
        </div>
        <button
          type="button"
          className="btn small"
          onClick={() => setCustomOpen(true)}
        >
          + {t("preset.customAdd")}
        </button>
        <span className="muted toolbar-count">{visible.length}</span>
      </div>

      <div className="toolbar">
        <div className="segmented">
          {CATEGORIES.map((item) => (
            <button
              key={item}
              type="button"
              className={category === item ? "active" : ""}
              onClick={() => setCategory(item)}
            >
              {t(`preset.cat.${item}`)}
            </button>
          ))}
        </div>
        <div className="segmented">
          {STATUSES.map((item) => (
            <button
              key={item}
              type="button"
              className={status === item ? "active" : ""}
              onClick={() => setStatus(item)}
            >
              {t(`preset.status.${item}`)}
            </button>
          ))}
        </div>
      </div>


      {cloud.length > 0 ? (
        <section className="preset-section">
          <h3 className="section-label">
            {t("preset.section.cloud")}
            <span>{cloud.length}</span>
          </h3>
          {renderGrid(cloud)}
        </section>
      ) : null}

      {local.length > 0 ? (
        <section className="preset-section">
          <h3 className="section-label">
            {t("preset.section.local")}
            <span>{local.length}</span>
          </h3>
          {renderGrid(local)}
        </section>
      ) : null}

      {visible.length === 0 ? (
        <div className="empty small">
          <h2>{t("presets.empty")}</h2>
        </div>
      ) : null}

      {selected ? (
        <PresetDialog
          key={selected.id}
          preset={selected}
          existing={selectedEntry?.provider}
          existingPath={selectedEntry?.path}
          flavor={snippetFlavor}
          configs={configs}
          onApplied={onApplied}
          onDeleted={(id) =>
            setPresets((items) => items.filter((item) => item.id !== id))
          }
          onClose={() => setSelected(null)}
          t={t}
        />
      ) : null}

      {customOpen ? (
        <CustomPresetDialog
          presets={presets}
          configs={configs}
          onClose={() => setCustomOpen(false)}
          onSaved={(items) => setPresets(items)}
          onApplied={onApplied}
          t={t}
        />
      ) : null}
    </div>
  );
}

function normalizeBaseUrl(input: string): string {
  const value = input.trim().replace(/\/+$/, "");
  if (!value) return "";
  if (value.startsWith("http://") || value.startsWith("https://")) return value;
  return `https://${value}`;
}

function toV1Package(packageName: string): string {
  const value = packageName.toLowerCase();
  if (value.includes("anthropic")) return "@ai-sdk/anthropic";
  if (value.includes("google") || value.includes("gemini")) return "@ai-sdk/google";
  if (value.startsWith("@ai-sdk/")) return packageName;
  return "@ai-sdk/openai-compatible";
}

function toV2Package(packageName: string): string {
  const value = packageName.toLowerCase();
  if (value.includes("anthropic")) return "@opencode/ai/providers/anthropic";
  if (value.includes("google") || value.includes("gemini")) {
    return "@opencode/ai/providers/google";
  }
  if (value.startsWith("@opencode/")) return packageName;
  return "@opencode/ai/providers/openai-compatible";
}

function keyFilePath(id: string): string {
  return `~/.config/relay/keys/${id.trim() || "provider"}.key`;
}

function buildSnippet(
  form: {
    id: string;
    name: string;
    baseUrl: string;
    packageName: string;
    keyFile: string;
    model: string;
  },
  flavor: "v1" | "v2",
): string {
  const id = form.id.trim() || "provider";
  const baseUrl = normalizeBaseUrl(form.baseUrl);
  const keyFile = form.keyFile.trim();
  const apiKey = keyFile ? `{file:${keyFile}}` : "";
  const model = form.model.trim();
  const name = form.name.trim() || id;
  const models = model ? { [model]: { name: model } } : {};

  if (flavor === "v1") {
    const snippet = {
      provider: {
        [id]: {
          name,
          npm: toV1Package(form.packageName),
          options: {
            baseURL: baseUrl,
            ...(apiKey ? { apiKey } : {}),
          },
          models,
        },
      },
    };
    return `// Relay provider snippet — V1 (provider / npm / options)\n${JSON.stringify(
      snippet,
      null,
      2,
    )}\n`;
  }

  const snippet = {
    providers: {
      [id]: {
        name,
        package: toV2Package(form.packageName),
        settings: {
          baseURL: baseUrl,
          ...(apiKey ? { apiKey } : {}),
        },
        models,
      },
    },
  };
  return `// Relay provider snippet — V2 (providers / package / settings)\n${JSON.stringify(
    snippet,
    null,
    2,
  )}\n`;
}

function inferAuthStyle(
  existing: ProviderSummary | undefined,
  fallback: AuthStyle,
): AuthStyle {
  if (!existing) return fallback;
  const packageName = (existing.package ?? existing.npm ?? "").toLowerCase();
  const base = (existing.baseUrl ?? "").toLowerCase();
  if (packageName.includes("anthropic") || base.includes("anthropic")) {
    return "anthropic";
  }
  if (packageName.includes("google") || base.includes("googleapis")) {
    return "google";
  }
  if (existing.auth === "none") return "none";
  return "openai";
}

function PresetDialog({
  preset,
  existing,
  existingPath,
  flavor,
  configs,
  onApplied,
  onDeleted,
  onClose,
  t,
}: {
  preset: Preset;
  existing?: ProviderSummary;
  existingPath?: string;
  flavor: "v1" | "v2";
  configs: ConfigSummary[];
  onApplied: () => void;
  onDeleted?: (id: string) => void;
  onClose: () => void;
  t: (k: string) => string;
}) {
  const [id, setId] = useState(existing?.id ?? preset.id);
  const [name, setName] = useState(existing?.name ?? preset.name);
  const [baseUrl, setBaseUrl] = useState(existing?.baseUrl ?? preset.baseUrl);
  const [packageName, setPackageName] = useState(
    existing?.package ?? existing?.npm ?? preset.package,
  );
  const [authStyle, setAuthStyle] = useState<AuthStyle>(
    inferAuthStyle(existing, preset.authStyle),
  );
  const [model, setModel] = useState("");
  const [apiKey, setApiKey] = useState("");
  const [hasKey, setHasKey] = useState(false);
  const keyInputRef = useRef<HTMLInputElement>(null);
  const [vaultMode, setVaultMode] = useState<string>("none");
  const [snippetFlavor, setSnippetFlavor] = useState<"v1" | "v2">(flavor);
  const targets = configs.filter((config) => config.file.exists);
  const [target, setTarget] = useState(targets[0]?.file.path ?? "");
  const [busy, setBusy] = useState<string | null>(null);
  const [result, setResult] = useState<ProbeResult | null>(null);
  const setNote = useToastMessage("ok");
  const setError = useToastMessage("danger");

  useEffect(() => {
    void vaultInfo()
      .then((info) => setVaultMode(info.keyRef))
      .catch(() => setVaultMode("none"));
    void secretStatus(existing?.id ?? preset.id)
      .then(setHasKey)
      .catch(() => setHasKey(false));
  }, [existing?.id, preset.id]);

  async function test(mode: "models" | "chat") {
    setBusy(mode);
    setResult(null);
    try {
      const sameTarget = !existing || existing.id === id;
      if (existing && existingPath && sameTarget) {
        const probe = await probeProvider(existingPath, existing.id, mode);
        setResult(probe);
      } else {
        if (!baseUrl.trim()) throw new Error(t("preset.needBaseUrl"));
        if (mode === "chat" && !model.trim()) {
          throw new Error(t("preset.needModel"));
        }
        const probe = await probeDraft({
          baseUrl: normalizeBaseUrl(baseUrl),
          authStyle,
          model: model.trim() || null,
          apiKey: apiKey.trim() || null,
          envRef: null,
          mode,
        });
        setResult(probe);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  }

  async function save() {
    setBusy("save");
    try {
      // Read the live input as a fallback: on some WebViews the click can be
      // processed before the last controlled-input update lands.
      const typedKey =
        apiKey.trim() || keyInputRef.current?.value.trim() || "";
      if (!typedKey && !hasKey) throw new Error(t("cred.needSecret"));
      const providerId = id.trim();
      if (typedKey) {
        await withTimeout(
          saveProviderSecret(providerId, typedKey),
          10_000,
          t("probe.timeout"),
        );
        const written = await withTimeout(
          exportSecretToFile(providerId, keyFilePath(providerId)),
          10_000,
          t("probe.timeout"),
        ).catch(() => null);
        setApiKey("");
        setHasKey(true);
        const info = await withTimeout(
          vaultInfo(),
          5_000,
          t("probe.timeout"),
        ).catch(() => null);
        if (info) setVaultMode(info.keyRef);
        const mode =
          info?.keyRef === "legacy" ? t("vault.legacy") : t("vault.local");
        setNote(
          written
            ? `${t("cred.saved")} · ${mode} · ${written}`
            : `${t("cred.saved")} · ${mode}`,
        );
      }

      // Saving a provider's key also configures it, so the configured list
      // reflects reality without a second write step.
      const draft = {
        id: providerId,
        name: name.trim(),
        baseUrl: normalizeBaseUrl(baseUrl),
        package: packageName,
        keyFile: authStyle === "none" ? null : keyFilePath(providerId),
        authStyle,
        model: model.trim() || null,
        modelName: null,
      };
      if (existing && existingPath && existing.id === providerId) {
        // Update the block where the provider actually lives (baseURL,
        // package, key-file ref), keeping its models.
        const schema = configs.find(
          (config) => config.file.path === existingPath,
        )?.schemaVersion;
        await withTimeout(
          updateProvider(existingPath, draft, schema === "v1" ? "v1" : "v2"),
          10_000,
          t("probe.timeout"),
        );
      } else if (target) {
        try {
          await withTimeout(
            addProvider(target, draft, snippetFlavor),
            10_000,
            t("probe.timeout"),
          );
        } catch (err) {
          const message = err instanceof Error ? err.message : String(err);
          if (!message.includes("已存在") && !message.includes("exists")) {
            setError(message);
            setBusy(null);
            return;
          }
        }
      }
      onApplied();
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  }

  async function copy() {
    const ok = await copyText(
      buildSnippet(
        {
          id,
          name,
          baseUrl,
          packageName,
          keyFile: hasKey ? keyFilePath(id) : "",
          model,
        },
        snippetFlavor,
      ),
    );
    setNote(ok ? t("preset.copied") : t("preset.copyFailed"));
  }

  async function writeConfig() {
    if (!target) {
      setError(t("preset.noConfig"));
      return;
    }
    setBusy("write");
    try {
      const result = await addProvider(
        target,
        {
          id: id.trim(),
          name: name.trim(),
          baseUrl: normalizeBaseUrl(baseUrl),
          package: packageName,
          keyFile: hasKey ? keyFilePath(id) : null,
          authStyle,
          model: model.trim() || null,
          modelName: null,
        },
        snippetFlavor,
      );
      setNote(`${t("preset.written")} · ${shortPath(result.path)} · ${result.flavor.toUpperCase()}`);
      onApplied();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  }

  async function removeCustom() {
    if (!(await confirmAction(t("custom.confirmRemove")))) return;
    setBusy("delete");
    try {
      const providerId = (existing?.id ?? preset.id).trim();
      const entry =
        existingPath ?? configs
          .flatMap((config) => config.providers.map((provider) => ({ provider, path: config.file.path })))
          .find((item) => item.provider.id === providerId)?.path;
      await deleteCustomPreset(providerId);
      await deleteProviderSecret(providerId).catch(() => {});
      if (entry) {
        await removeProvider(entry, providerId).catch(() => {});
        await clearProbeCache(entry, providerId).catch(() => {});
      }
      onDeleted?.(providerId);
      onApplied();
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
      setBusy(null);
    }
  }

  return (
    <Modal
      title={preset.name}
      subtitle={preset.baseUrl}
      onClose={onClose}
      wide
      footer={
        <>
          <button type="button" className="btn" onClick={onClose}>
            {t("action.close")}
          </button>
          {preset.custom ? (
            <button
              type="button"
              className="btn danger"
              onClick={() => void removeCustom()}
              disabled={busy !== null}
            >
              {busy === "delete" ? t("misc.deleting") : t("custom.delete")}
            </button>
          ) : null}
          <span className="spacer" />
          <button
            type="button"
            className="btn"
            onClick={() => void writeConfig()}
            disabled={busy !== null || !target}
          >
            {busy === "write" ? t("misc.saving") : t("preset.writeConfig")}
          </button>
          <button type="button" className="btn" onClick={copy}>
            {t("preset.copy")}
          </button>
          <button
            type="button"
            className="btn primary"
            onClick={save}
            disabled={busy !== null}
          >
            {busy === "save" ? t("misc.saving") : t("cred.save")}
          </button>
        </>
      }
    >
      {existing ? (
        <div className="cred-status">
          <Badge tone={existing.authOk === false ? "warn" : "ok"}>
            {existing.authOk === false
              ? t("preset.missingKey")
              : t("preset.configured")}
          </Badge>
          <span className="muted">
            {existing.authOk === false
              ? t("preset.missingKeyHint")
              : t("preset.usingExisting")}
          </span>
        </div>
      ) : null}

      <div className="form-grid">
        <label className="field">
          <span>{t("preset.id")}</span>
          <input
            value={id}
            onChange={(event) => setId(event.target.value)}
            className="mono"
            spellCheck={false}
            readOnly={Boolean(existing)}
            title={existing ? t("preset.idLocked") : undefined}
          />
        </label>
        <label className="field">
          <span>{t("preset.name")}</span>
          <input value={name} onChange={(event) => setName(event.target.value)} />
        </label>
        <label className="field field-wide">
          <span>{t("preset.baseUrl")}</span>
          <input
            value={baseUrl}
            onChange={(event) => setBaseUrl(event.target.value)}
            className="mono"
            spellCheck={false}
          />
        </label>
        <label className="field field-wide">
          <span>{t("preset.package")}</span>
          <input
            value={packageName}
            onChange={(event) => setPackageName(event.target.value)}
            className="mono"
            spellCheck={false}
          />
        </label>
        <label className="field">
          <span>{t("preset.auth")}</span>
          <select
            value={authStyle}
            onChange={(event) => setAuthStyle(event.target.value as AuthStyle)}
          >
            <option value="openai">OpenAI compatible</option>
            <option value="anthropic">Anthropic</option>
            <option value="google">Google</option>
            <option value="none">No auth</option>
          </select>
        </label>
        <label className="field">
          <span>{t("preset.snippetFlavor")}</span>
          <select
            value={snippetFlavor}
            onChange={(event) =>
              setSnippetFlavor(event.target.value as "v1" | "v2")
            }
          >
            <option value="v2">{t("preset.flavorV2")}</option>
            <option value="v1">{t("preset.flavorV1")}</option>
          </select>
        </label>
        <label className="field">
          <span>{t("preset.testModel")}</span>
          <input
            value={model}
            onChange={(event) => setModel(event.target.value)}
            className="mono"
            spellCheck={false}
            placeholder="gpt-6.2-sol"
          />
        </label>
        <label className="field field-wide">
          <span>{t("cred.secret")}</span>
          <input
            ref={keyInputRef}
            type="password"
            value={apiKey}
            onChange={(event) => setApiKey(event.target.value)}
            autoComplete="off"
            spellCheck={false}
            placeholder={t("cred.placeholder")}
          />
        </label>
        <p className="hint field-wide">
          {t("cred.vaultHint")}
          {" · "}
          {vaultMode === "legacy"
            ? t("vault.legacy")
            : vaultMode === "local"
              ? t("vault.local")
              : t("vault.pending")}
        </p>
        <p className="hint field-wide">
          {t("cred.keyFileHint")}
          {" · "}
          <span className="mono">{keyFilePath(id)}</span>
        </p>
      </div>

      <label className="field field-wide" style={{ marginTop: 12 }}>
        <span>{t("preset.target")}</span>
        <select
          value={target}
          onChange={(event) => setTarget(event.target.value)}
        >
          {targets.length === 0 ? (
            <option value="">{t("preset.noConfig")}</option>
          ) : null}
          {targets.map((config) => (
            <option value={config.file.path} key={config.file.path}>
              [{t(`scope.${config.file.scope}`)}] {shortPath(config.file.path)} ·{" "}
              {config.schemaVersion.toUpperCase()}
            </option>
          ))}
        </select>
      </label>

      <p className="hint">{preset.note}</p>

      <div className="row-actions">
        <button
          type="button"
          className="btn small"
          onClick={() => void test("models")}
          disabled={busy !== null}
        >
          {t("probe.models")}
        </button>
        <button
          type="button"
          className="btn small"
          onClick={() => void test("chat")}
          disabled={busy !== null}
        >
          {t("probe.chat")}
        </button>
        {preset.docs ? (
          <button
            type="button"
            className="btn small"
            onClick={() => void openExternal(preset.docs)}
          >
            {t("preset.docs")}
          </button>
        ) : null}
      </div>

      {busy === "models" || busy === "chat" ? (
        <ProbeView result={null} loading t={t} />
      ) : result ? (
        <ProbeView result={result} loading={false} t={t} />
      ) : null}

    </Modal>
  );
}

function CustomPresetDialog({
  presets,
  configs,
  onClose,
  onSaved,
  onApplied,
  t,
}: {
  presets: Preset[];
  configs: ConfigSummary[];
  onClose: () => void;
  onSaved: (items: Preset[]) => void;
  onApplied: () => void;
  t: (k: string) => string;
}) {
  const pushToast = useToast();
  const [form, setForm] = useState<Preset>({ ...EMPTY_CUSTOM });
  const [editing, setEditing] = useState(false);
  const [busy, setBusy] = useState(false);
  const [phase, setPhase] = useState<"saving" | "testing" | null>(null);
  const setNote = useToastMessage("ok");
  const setError = useToastMessage("danger");
  const [apiKey, setApiKey] = useState("");
  const [hasKey, setHasKey] = useState(false);
  const [model, setModel] = useState("");
  const keyInputRef = useRef<HTMLInputElement>(null);
  const targets = configs.filter((config) => config.file.exists);
  const [target, setTarget] = useState(targets[0]?.file.path ?? "");

  const custom = presets.filter((preset) => preset.custom);
  const providerId = form.id.trim();
  const existingProvider = configs
    .flatMap((config) =>
      config.providers.map((provider) => ({
        provider,
        path: config.file.path,
        schemaVersion: config.schemaVersion,
      })),
    )
    .find((item) => item.provider.id === providerId);

  useEffect(() => {
    if (!providerId) {
      setHasKey(false);
      return;
    }
    void secretStatus(providerId)
      .then(setHasKey)
      .catch(() => setHasKey(false));
  }, [providerId]);

  function patch(update: Partial<Preset>) {
    setForm((current) => ({ ...current, ...update }));
  }

  function edit(preset: Preset) {
    setForm({ ...preset });
    setEditing(true);
  }

  async function save() {
    setBusy(true);
    setPhase("saving");
    try {
      const id = form.id.trim();
      // Read the live DOM value too: on some WebViews the click can be
      // processed before the last controlled-input update lands.
      const typedKey =
        apiKey.trim() || keyInputRef.current?.value.trim() || "";
      if (form.authStyle !== "none" && !typedKey && !hasKey) {
        throw new Error(t("cred.needSecret"));
      }
      if (target && !form.baseUrl.trim()) {
        throw new Error(t("preset.needBaseUrl"));
      }

      const items = await withTimeout(
        saveCustomPreset({
          ...form,
          id,
          custom: true,
          native: false,
        }),
        10_000,
        t("probe.timeout"),
      );
      onSaved(items);

      if (typedKey) {
        try {
          await withTimeout(
            saveProviderSecret(id, typedKey),
            10_000,
            t("probe.timeout"),
          );
          await withTimeout(
            exportSecretToFile(id, keyFilePath(id)),
            10_000,
            t("probe.timeout"),
          );
        } catch (err) {
          throw new Error(
            `${t("custom.keyFileFailed")}：${
              err instanceof Error ? err.message : String(err)
            }`,
          );
        }
        setApiKey("");
        setHasKey(true);
      }

      const draft = {
        id,
        name: form.name.trim() || id,
        baseUrl: normalizeBaseUrl(form.baseUrl),
        package:
          form.package.trim() ||
          "@opencode/ai/providers/openai-compatible",
        keyFile: form.authStyle === "none" ? null : keyFilePath(id),
        authStyle: form.authStyle,
        model: model.trim() || null,
        modelName: null,
      };
      // Existing providers must be UPDATED: `add_provider` refuses to
      // overwrite, which previously left a stale baseURL in the config.
      let writtenPath: string | null = null;
      if (existingProvider) {
        await withTimeout(
          updateProvider(
            existingProvider.path,
            draft,
            existingProvider.schemaVersion === "v1" ? "v1" : "v2",
          ),
          10_000,
          t("probe.timeout"),
        );
        writtenPath = existingProvider.path;
      } else if (target) {
        const targetSchema = configs.find(
          (config) => config.file.path === target,
        )?.schemaVersion;
        try {
          await withTimeout(
            addProvider(
              target,
              draft,
              targetSchema === "v1" ? "v1" : "v2",
            ),
            10_000,
            t("probe.timeout"),
          );
          writtenPath = target;
        } catch (err) {
          const message = err instanceof Error ? err.message : String(err);
          if (!message.includes("已存在") && !message.includes("exists")) {
            throw err;
          }
        }
      }

      // Connectivity test (single bounded probe) instead of a full catalog
      // scan: reachable + auth OK = saved and applied.
      if (writtenPath) {
        setPhase("testing");
        const testModel = model.trim();
        const probe = await withTimeout(
          probeProvider(
            writtenPath,
            id,
            testModel ? "chat" : "models",
            testModel || undefined,
          ),
          12_000,
          t("probe.timeout"),
        );
        if (!probe.ok) {
          setError(
            `${t("custom.connectFail")} · ${t("custom.written")}：${probeFailure(probe, t)}`,
          );
          onApplied();
          return;
        }
      }

      pushToast("ok", t("custom.connectOk"));
      onApplied();
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setPhase(null);
      setBusy(false);
    }
  }

  async function remove(id: string) {
    if (!(await confirmAction(t("custom.confirmRemove")))) return;
    setBusy(true);
    try {
      const entry = configs
        .flatMap((config) =>
          config.providers.map((provider) => ({
            provider,
            path: config.file.path,
          })),
        )
        .find((item) => item.provider.id === id);
      const items = await deleteCustomPreset(id);
      onSaved(items);
      await deleteProviderSecret(id).catch(() => {});
      if (entry) {
        await removeProvider(entry.path, id).catch(() => {});
        await clearProbeCache(entry.path, id).catch(() => {});
      }
      onApplied();
      setNote(t("custom.removed"));
      if (form.id === id) {
        setForm({ ...EMPTY_CUSTOM });
        setEditing(false);
        setModel("");
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Modal
      title={t("custom.title")}
      subtitle={t("custom.subtitle")}
      onClose={onClose}
      wide
      footer={
        <>
          <button type="button" className="btn" onClick={onClose}>
            {t("action.close")}
          </button>
          {editing ? (
            <button
              type="button"
              className="btn danger"
              onClick={() => void remove(form.id)}
              disabled={busy}
            >
              {busy ? t("misc.deleting") : t("custom.delete")}
            </button>
          ) : null}
          <span className="spacer" />
          <button
            type="button"
            className="btn primary"
            onClick={() => void save()}
            disabled={busy}
          >
            {busy
              ? phase === "testing"
                ? t("misc.testing")
                : t("misc.saving")
              : editing
                ? t("custom.saveChanges")
                : t("custom.saveApply")}
          </button>
        </>
      }
    >
      <div className="form-grid">
        <label className="field">
          <span>{t("preset.id")}</span>
          <input
            value={form.id}
            onChange={(event) => patch({ id: event.target.value })}
            className="mono"
            spellCheck={false}
            readOnly={editing}
          />
        </label>
        <label className="field">
          <span>{t("preset.name")}</span>
          <input
            value={form.name}
            onChange={(event) => patch({ name: event.target.value })}
          />
        </label>
        <label className="field field-wide">
          <span>{t("preset.baseUrl")}</span>
          <input
            value={form.baseUrl}
            onChange={(event) => patch({ baseUrl: event.target.value })}
            className="mono"
            spellCheck={false}
            placeholder="https://api.example.com/v1"
          />
        </label>
        <label className="field field-wide">
          <span>{t("preset.package")}</span>
          <input
            value={form.package}
            onChange={(event) => patch({ package: event.target.value })}
            className="mono"
            spellCheck={false}
          />
        </label>
        <label className="field field-wide">
          <span>{t("cred.secret")}</span>
          <input
            ref={keyInputRef}
            type="password"
            value={apiKey}
            onChange={(event) => {
              setApiKey(event.target.value);
            }}
            autoComplete="off"
            spellCheck={false}
            placeholder={
              hasKey ? t("custom.keySaved") : t("cred.placeholder")
            }
          />
        </label>
        <p className="hint field-wide">{t("custom.keyHint")}</p>
        <label className="field field-wide">
          <span>{t("preset.target")}</span>
          <select
            value={target}
            onChange={(event) => setTarget(event.target.value)}
          >
            {targets.length === 0 ? (
              <option value="">{t("preset.noConfig")}</option>
            ) : null}
            {targets.map((config) => (
              <option value={config.file.path} key={config.file.path}>
                [{t(`scope.${config.file.scope}`)}]{" "}
                {shortPath(config.file.path)} ·{" "}
                {config.schemaVersion.toUpperCase()}
              </option>
            ))}
          </select>
        </label>
        {existingProvider ? (
          <p className="hint field-wide">{t("custom.alreadyConfigured")}</p>
        ) : null}
        <label className="field">
          <span>{t("preset.auth")}</span>
          <select
            value={form.authStyle}
            onChange={(event) =>
              patch({ authStyle: event.target.value as AuthStyle })
            }
          >
            <option value="openai">OpenAI compatible</option>
            <option value="anthropic">Anthropic</option>
            <option value="google">Google</option>
            <option value="none">No auth</option>
          </select>
        </label>
        <label className="field">
          <span>{t("custom.modelId")}</span>
          <input
            value={model}
            onChange={(event) => setModel(event.target.value)}
            className="mono"
            spellCheck={false}
            placeholder="gpt-4o-mini"
          />
        </label>
        <label className="field">
          <span>{t("preset.category")}</span>
          <select
            value={form.category}
            onChange={(event) =>
              patch({ category: event.target.value as Preset["category"] })
            }
          >
            <option value="aggregator">{t("preset.cat.aggregator")}</option>
            <option value="lab">{t("preset.cat.lab")}</option>
            <option value="cloud">{t("preset.cat.cloud")}</option>
            <option value="cn">{t("preset.cat.cn")}</option>
            <option value="local">{t("preset.cat.local")}</option>
          </select>
        </label>
        <label className="field">
          <span>{t("preset.docs")}</span>
          <input
            value={form.docs}
            onChange={(event) => patch({ docs: event.target.value })}
            className="mono"
            spellCheck={false}
          />
        </label>
        <label className="field field-wide">
          <span>{t("preset.noteLabel")}</span>
          <textarea
            value={form.note}
            onChange={(event) => patch({ note: event.target.value })}
            rows={2}
          />
        </label>
      </div>

      <p className="hint">{t("custom.hint")}</p>

      <h3 className="subhead">{t("custom.existing")}</h3>
      {custom.length === 0 ? (
        <div className="muted pad">{t("custom.empty")}</div>
      ) : (
        <div className="custom-list">
          {custom.map((preset) => (
            <div className="custom-row" key={preset.id}>
              <span className="mono">{preset.id}</span>
              <span>{preset.name}</span>
              <span className="spacer" />
              <button type="button" className="link-btn" onClick={() => edit(preset)}>
                {t("custom.edit")}
              </button>
              <button
                type="button"
                className="link-btn danger-link"
                onClick={() => void remove(preset.id)}
              >
                {t("custom.delete")}
              </button>
            </div>
          ))}
        </div>
      )}

    </Modal>
  );
}
