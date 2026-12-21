import { useEffect, useMemo, useState } from "react";
import {
  addProvider,
  listPresets,
  syncModels,
  vaultIds,
} from "../api";
import type { ConfigSummary } from "../types";
import { Presets } from "./Presets";
import { Providers } from "./Providers";

type Tab = "configured" | "presets";

export function ProvidersPage({
  configs,
  t,
  onApplied,
}: {
  configs: ConfigSummary[];
  t: (k: string) => string;
  onApplied: () => void;
}) {
  const [tab, setTab] = useState<Tab>("configured");
  const [vaultKeys, setVaultKeys] = useState<string[]>([]);

  useEffect(() => {
    void vaultIds()
      .then(setVaultKeys)
      .catch(() => setVaultKeys([]));
  }, [configs]);

  const configuredIds = useMemo(
    () =>
      new Set(
        configs.flatMap((config) =>
          config.providers
            .filter((provider) => provider.authOk !== false)
            .map((provider) => provider.id),
        ),
      ),
    [configs],
  );
  const vaultOnly = useMemo(
    () => vaultKeys.filter((id) => !configuredIds.has(id)),
    [vaultKeys, configuredIds],
  );
  const providerCount = new Set([...configuredIds, ...vaultKeys]).size;

  async function adoptVaultProvider(id: string) {
    const target = configs.find((config) => config.file.exists);
    if (!target) return;
    const items = await listPresets();
    const preset =
      items.find((item) => item.id === id) ??
      items.find((item) => item.id === "opencode");
    if (!preset) return;
    const baseUrl =
      id === "opencode-go"
        ? "https://opencode.ai/inference/go/openai/v1"
        : preset.baseUrl;
    await addProvider(
      target.file.path,
      {
        id,
        name: preset.name,
        baseUrl,
        package: preset.package,
        keyFile: `~/.config/relay/keys/${id}.key`,
        authStyle: preset.authStyle,
        model: null,
        modelName: null,
      },
      target.schemaVersion === "v1" ? "v1" : "v2",
    );
    void syncModels(target.file.path, id).catch(() => {});
    onApplied();
  }

  return (
    <div className="stack">
      <div className="subtabs" role="tablist">
        <button
          type="button"
          role="tab"
          aria-selected={tab === "configured"}
          className={tab === "configured" ? "active" : ""}
          onClick={() => setTab("configured")}
        >
          {t("providers.tab.configured")}
          <span className="subtab-count">{providerCount}</span>
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === "presets"}
          className={tab === "presets" ? "active" : ""}
          onClick={() => setTab("presets")}
        >
          {t("providers.tab.presets")}
        </button>
      </div>

      {tab === "configured" ? (
        <Providers
          configs={configs}
          t={t}
          onApplied={onApplied}
          vaultOnly={vaultOnly}
          onAdopt={(id) => void adoptVaultProvider(id)}
        />
      ) : (
        <Presets configs={configs} t={t} onApplied={onApplied} />
      )}
    </div>
  );
}
