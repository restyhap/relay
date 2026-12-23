import { useState } from "react";
import {
  confirmAction,
  disableModel,
  enableModel,
  importCandidates,
  removeModels,
  reviewCandidate,
  writeConfigSection,
} from "../api";
import type {
  CandidateImportTarget,
  ConfigSummary,
  EnvironmentReport,
  MissingModel,
  ModelAvailabilityReport,
  NewCandidate,
  PermanentIgnores,
  ProviderAvailability,
} from "../types";
import { formatBytes, formatTime, providerDisplayName, shortPath } from "../format";
import { isWarningIgnored } from "../permanentIgnores";
import { Badge } from "./Badge";
import { Logo } from "./Logo";
import { EnvironmentSetup } from "./EnvironmentSetup";
import { useToast, useToastMessage } from "./Toast";

function scopeTone(scope: string) {
  return scope === "project" ? "ok" : scope === "env" ? "warn" : "accent";
}

function levelTone(level: string) {
  return level === "error" ? "danger" : level === "warn" ? "warn" : "accent";
}

export function Overview({
  configs,
  permanent,
  t,
  onPick,
  onCreate,
  onReveal,
  onDiagnostics,
  env,
  onEnvironment,
  availability,
  availabilityChecking,
  onCheckAvailability,
  onAvailabilityChange,
  onApplied,
}: {
  configs: ConfigSummary[];
  permanent: PermanentIgnores | null;
  t: (k: string) => string;
  onPick: () => void;
  onCreate: () => void;
  onReveal: (path: string) => void;
  onDiagnostics: () => void;
  env: EnvironmentReport | null;
  onEnvironment: (env: EnvironmentReport) => void;
  availability: ModelAvailabilityReport | null;
  availabilityChecking: boolean;
  onCheckAvailability: () => void;
  onAvailabilityChange: (report: ModelAvailabilityReport) => void;
  onApplied: () => void;
}) {
  const [savingDefault, setSavingDefault] = useState(false);
  const [disabling, setDisabling] = useState<string | null>(null);
  const [batchDeleting, setBatchDeleting] = useState(false);
  const [enablingCandidate, setEnablingCandidate] = useState<string | null>(null);
  const [importingCandidates, setImportingCandidates] = useState(false);
  const [reviewingCandidate, setReviewingCandidate] = useState<string | null>(null);
  const setDefaultError = useToastMessage("danger");
  const setAvailabilityError = useToastMessage("danger");
  const pushToast = useToast();
  const providerIds = new Set<string>();
  const modelStates = new Map<string, boolean>();

  for (const config of configs) {
    for (const provider of config.providers) {
      providerIds.add(provider.id);
      for (const model of provider.models) {
        const key = `${provider.id}/${model.id}`;
        const previous = modelStates.get(key);
        modelStates.set(key, previous === undefined ? model.disabled : previous && model.disabled);
      }
    }
  }

  const enabledModels = [...modelStates.values()].filter((disabled) => !disabled).length;
  const effective = configs.find((config) => config.defaultModel);
  const defaultTarget = effective ?? configs.find((config) => config.file.exists);
  const defaultGroups = new Map<string, Array<{ value: string; label: string }>>();
  for (const config of configs) {
    for (const provider of config.providers) {
      for (const model of provider.models) {
        if (model.disabled) continue;
        const value = `${provider.id}/${model.id}`;
        const providerLabel = providerDisplayName(provider) ?? provider.id;
        const group = defaultGroups.get(providerLabel) ?? [];
        if (!group.some((item) => item.value === value)) {
          group.push({
            value,
            label: `${provider.id} · ${model.name ?? model.id}`,
          });
        }
        defaultGroups.set(providerLabel, group);
      }
    }
  }
  const currentDefault = effective?.defaultModel ?? "";
  const hasCurrentOption = [...defaultGroups.values()].some((items) =>
    items.some((item) => item.value === currentDefault),
  );

  async function changeDefaultModel(value: string) {
    if (!defaultTarget) return;
    setSavingDefault(true);
    setDefaultError(null);
    try {
      await writeConfigSection(
        defaultTarget.file.path,
        "model",
        value.trim() ? value : null,
      );
      onApplied();
    } catch (err) {
      setDefaultError(err instanceof Error ? err.message : String(err));
    } finally {
      setSavingDefault(false);
    }
  }
  const warnings = configs.flatMap((config) =>
    config.warnings
      .filter(
        (warning) => !isWarningIgnored(permanent, config.file.path, warning),
      )
      .map((warning) => ({ ...warning, file: config.file.path })),
  );
  const errors = configs.filter((config) => config.parseError);

  const hasConfig = configs.some((config) => config.file.exists);

  const configPaths = new Set(configs.map((config) => config.file.path));
  // 只显示“配置里仍启用”的模型：在别处禁用后，旧的检测结果不应继续告警。
  const enabledKeys = new Set<string>();
  for (const config of configs) {
    for (const provider of config.providers) {
      for (const model of provider.models) {
        if (!model.disabled) {
          enabledKeys.add(`${config.file.path}|${provider.id}|${model.id}`);
        }
      }
    }
  }
  const availableProviders = (availability?.providers ?? [])
    .filter((item) => configPaths.has(item.configPath))
    .map((item) => ({
      ...item,
      missing: item.missing.filter((model) =>
        enabledKeys.has(`${item.configPath}|${item.provider}|${model.model}`),
      ),
    }));
  const availabilityRows = availableProviders.flatMap((provider) =>
    provider.missing.map((model) => ({ provider, model })),
  );
  const availabilityErrors = availableProviders.filter((item) => item.error);
  const checkedProviders = availableProviders.filter((item) => !item.error);
  const checkedModels = checkedProviders.reduce((sum, item) => sum + item.checked, 0);
  const missingTotal = availabilityRows.length;
  const defaultMissingModel =
    effective?.defaultModel &&
    availabilityRows.some(
      ({ provider, model }) =>
        effective.defaultModel === `${provider.provider}/${model.model}`,
    )
      ? effective.defaultModel
      : null;
  const checkedAtMs = availability?.checkedAt
    ? availability.checkedAt * 1000
    : null;
  const chainIssues = availability?.chainIssues ?? [];
  const candidateConfigState = new Map<
    string,
    { disabled: boolean; autoImported: boolean }
  >();
  for (const config of configs) {
    for (const provider of config.providers) {
      for (const model of provider.models) {
        const key = `${provider.id}/${model.id}`;
        const previous = candidateConfigState.get(key);
        candidateConfigState.set(key, {
          disabled: previous ? previous.disabled && model.disabled : model.disabled,
          autoImported: Boolean(previous?.autoImported || model.relay?.autoImported),
        });
      }
    }
  }
  // 新增候选以配置文件为准：配置里已不存在的不展示，启用与待查看状态也读配置。
  const candidates = (availability?.candidates ?? []).flatMap((candidate) => {
    const state = candidateConfigState.get(candidate.key);
    if (!state) return [];
    return [
      {
        ...candidate,
        enabled: !state.disabled,
        autoImported: state.autoImported,
      },
    ];
  });
  const autoDisabled = availability?.autoDisabled ?? [];

  function candidateConfigPath(candidate: NewCandidate): string | null {
    const target = configs.find(
      (config) =>
        config.file.exists &&
        config.providers.some(
          (provider) =>
            provider.id === candidate.provider &&
            provider.models.some((model) => model.id === candidate.modelId),
        ),
    );
    return target?.file.path ?? null;
  }

  async function enableCandidate(candidate: NewCandidate) {
    if (enablingCandidate) return;
    const configPath = candidateConfigPath(candidate);
    if (!configPath) {
      setAvailabilityError(t("avail.candidate.missingInConfig"));
      return;
    }
    setEnablingCandidate(candidate.key);
    setAvailabilityError(null);
    try {
      await enableModel(configPath, candidate.provider, candidate.modelId);
      if (availability) {
        onAvailabilityChange({
          ...availability,
          candidates: (availability.candidates ?? []).map((item) =>
            item.key === candidate.key ? { ...item, enabled: true } : item,
          ),
        });
      }
      onApplied();
    } catch (err) {
      setAvailabilityError(err instanceof Error ? err.message : String(err));
    } finally {
      setEnablingCandidate(null);
    }
  }

  async function deleteMissingModels() {
    if (!availability || missingTotal === 0 || batchDeleting) return;
    const proceed = await confirmAction(
      t("avail.batchDeleteConfirm").replace("{n}", String(missingTotal)),
      t("avail.batchDelete"),
    );
    if (!proceed) return;
    setBatchDeleting(true);
    setAvailabilityError(null);
    const groups = new Map<
      string,
      { configPath: string; provider: string; modelIds: string[] }
    >();
    for (const { provider, model } of availabilityRows) {
      const groupKey = `${provider.configPath} ${provider.provider}`;
      let group = groups.get(groupKey);
      if (!group) {
        group = {
          configPath: provider.configPath,
          provider: provider.provider,
          modelIds: [],
        };
        groups.set(groupKey, group);
      }
      group.modelIds.push(model.model);
    }
    const removedKeys = new Set<string>();
    const failures: string[] = [];
    let removedTotal = 0;
    try {
      for (const group of groups.values()) {
        try {
          removedTotal += await removeModels(
            group.configPath,
            group.provider,
            group.modelIds,
          );
          for (const modelId of group.modelIds) {
            removedKeys.add(
              `${group.configPath}|${group.provider}|${modelId}`,
            );
          }
        } catch (err) {
          failures.push(
            `${group.provider}: ${err instanceof Error ? err.message : String(err)}`,
          );
        }
      }
      if (removedKeys.size > 0) {
        onAvailabilityChange({
          ...availability,
          providers: availability.providers.map((item) => ({
            ...item,
            missing: item.missing.filter(
              (model) =>
                !removedKeys.has(
                  `${item.configPath}|${item.provider}|${model.model}`,
                ),
            ),
          })),
        });
        onApplied();
      }
      if (failures.length > 0) {
        setAvailabilityError(failures.join("；"));
      } else {
        pushToast(
          "ok",
          t("avail.batchDeleted").replace("{n}", String(removedTotal)),
        );
      }
    } finally {
      setBatchDeleting(false);
    }
  }

  async function importAllCandidates() {
    if (!availability || candidates.length === 0 || importingCandidates) return;
    const targets: CandidateImportTarget[] = [];
    for (const candidate of candidates) {
      const configPath = candidateConfigPath(candidate);
      if (!configPath) continue;
      targets.push({
        configPath,
        provider: candidate.provider,
        modelId: candidate.modelId,
        key: candidate.key,
      });
    }
    if (targets.length === 0) {
      setAvailabilityError(t("avail.candidate.missingInConfig"));
      return;
    }
    setImportingCandidates(true);
    setAvailabilityError(null);
    try {
      const outcome = await importCandidates(targets);
      const imported = new Set(outcome.importedKeys);
      const autoActivated = new Set(outcome.autoActivatedKeys);
      onAvailabilityChange({
        ...availability,
        candidates: candidates.flatMap((candidate) => {
          if (!imported.has(candidate.key)) return [candidate];
          if (autoActivated.has(candidate.key)) {
            return [{ ...candidate, enabled: true, autoImported: true }];
          }
          return [];
        }),
      });
      onApplied();
      pushToast(
        "ok",
        (outcome.autoActivatedKeys.length > 0
          ? t("avail.candidatesImportedAuto")
          : t("avail.candidatesImported")
        )
          .replace("{n}", String(outcome.importedKeys.length))
          .replace("{auto}", String(outcome.autoActivatedKeys.length)),
      );
    } catch (err) {
      setAvailabilityError(err instanceof Error ? err.message : String(err));
    } finally {
      setImportingCandidates(false);
    }
  }

  async function reviewAutoCandidate(candidate: NewCandidate) {
    if (!availability || reviewingCandidate) return;
    const configPath = candidateConfigPath(candidate);
    if (!configPath) {
      setAvailabilityError(t("avail.candidate.missingInConfig"));
      return;
    }
    setReviewingCandidate(candidate.key);
    setAvailabilityError(null);
    try {
      await reviewCandidate(configPath, candidate.key);
      onAvailabilityChange({
        ...availability,
        candidates: (availability.candidates ?? []).map((item) =>
          item.key === candidate.key
            ? { ...item, autoImported: false, enabled: true }
            : item,
        ),
      });
      onApplied();
    } catch (err) {
      setAvailabilityError(err instanceof Error ? err.message : String(err));
    } finally {
      setReviewingCandidate(null);
    }
  }

  async function disableMissing(
    provider: ProviderAvailability,
    model: MissingModel,
  ) {
    if (disabling) return;
    const key = `${provider.configPath}:${provider.provider}:${model.model}`;
    setDisabling(key);
    setAvailabilityError(null);
    try {
      await disableModel(provider.configPath, provider.provider, model.model);
      if (availability) {
        onAvailabilityChange({
          ...availability,
          providers: availability.providers.map((item) =>
            item.configPath === provider.configPath &&
            item.provider === provider.provider
              ? {
                  ...item,
                  missing: item.missing.filter(
                    (candidate) => candidate.model !== model.model,
                  ),
                }
              : item,
          ),
        });
      }
      onApplied();
    } catch (err) {
      setAvailabilityError(err instanceof Error ? err.message : String(err));
    } finally {
      setDisabling(null);
    }
  }

  if (env && (!env.opencode || !env.configExists)) {
    return (
      <EnvironmentSetup env={env} t={t} onEnvironment={onEnvironment} />
    );
  }

  if (!hasConfig) {
    return (
      <div className="empty">
        <Logo size={60} />
        <h2>{t("overview.empty.title")}</h2>
        <p>{t("overview.empty.body")}</p>
        <code className="mono">~/.config/opencode/opencode.jsonc</code>
        <p className="muted">{t("overview.empty.createHint")}</p>
        <div className="empty-actions">
          <button type="button" className="btn primary" onClick={onCreate}>
            {t("overview.empty.create")}
          </button>
          <button type="button" className="btn" onClick={onPick}>
            {t("action.pick")}
          </button>
        </div>
      </div>
    );
  }

  return (
    <div className="stack">
      {env?.configRepaired ? (
        <div className="note-ok">{t("env.repaired")}</div>
      ) : null}
      {env?.upgradeAvailable ? (
        <div className="banner upgrade">
          <div>
            <strong>{t("env.upgradeTitle")}</strong>
            <p>{t("env.upgradeBody")}</p>
          </div>
          <button type="button" className="btn small" onClick={onDiagnostics}>
            {t("env.upgradeAction")}
          </button>
        </div>
      ) : null}
      {env?.configIncompatible ? (
        <div className="banner error">
          <div>
            <strong>{t("env.incompatibleTitle")}</strong>
            <p>{t("env.incompatibleBody")}</p>
          </div>
        </div>
      ) : null}
      <div className="stats">
        <div className="stat">
          <span className="stat-value">{providerIds.size}</span>
          <span className="stat-label">{t("stat.providers")}</span>
        </div>
        <div className="stat">
          <span className="stat-value">{modelStates.size}</span>
          <span className="stat-label">{t("stat.models")}</span>
        </div>
        <div className="stat">
          <span className="stat-value">{enabledModels}</span>
          <span className="stat-label">{t("stat.enabled")}</span>
        </div>
        <div className="stat">
          <span className="stat-value">{configs.filter((c) => c.file.exists).length}</span>
          <span className="stat-label">{t("stat.files")}</span>
        </div>
      </div>

      <section className="panel">
        <div className="panel-head">
          <h2>{t("avail.unavailableTitle")}</h2>
          <div className="avail-actions">
            {checkedAtMs ? (
              <span className="muted avail-time">
                {t("avail.last").replace("{time}", formatTime(checkedAtMs))}
              </span>
            ) : null}
            {missingTotal > 0 ? (
              <button
                type="button"
                className="btn small danger"
                onClick={() => void deleteMissingModels()}
                disabled={availabilityChecking || batchDeleting}
              >
                {batchDeleting
                  ? t("avail.batchDeleting")
                  : t("avail.batchDelete").replace(
                      "{n}",
                      String(missingTotal),
                    )}
              </button>
            ) : null}
            <button
              type="button"
              className="btn small"
              onClick={onCheckAvailability}
              disabled={availabilityChecking}
              hidden={!checkedAtMs && !availabilityChecking}
            >
              {availabilityChecking ? t("avail.checking") : t("avail.recheck")}
            </button>
          </div>
        </div>
        <div className="avail-scroll">

        {missingTotal > 0 ? (
          <div className="note-warn">
            <strong>{t("avail.found").replace("{n}", String(missingTotal))}</strong>
            {defaultMissingModel ? (
              <p>
                {t("avail.defaultGone").replace(
                  "{model}",
                  defaultMissingModel,
                )}
              </p>
            ) : null}
            {autoDisabled.length > 0 ? (
              <p>{t("avail.autoDisabled").replace("{list}", autoDisabled.join("、"))}</p>
            ) : null}
          </div>
        ) : null}

        {autoDisabled.length > 0 && missingTotal === 0 ? (
          <p className="hint">
            {t("avail.autoDisabled").replace("{list}", autoDisabled.join("、"))}
          </p>
        ) : null}

        {checkedAtMs ? (
          <>
            <p className="hint avail-meta">
              {t("avail.checked")
                .replace("{p}", String(checkedProviders.length))
                .replace("{m}", String(checkedModels))}
            </p>
            {missingTotal === 0 ? (
              <div className="ok-row">{t("avail.ok")}</div>
            ) : (
              <ul className="warn-list avail-list">
                {availabilityRows.map(({ provider, model }) => {
                  const key = `${provider.configPath}:${provider.provider}:${model.model}`;
                  const severity = model.severity ?? "P1";
                  const lifecycle = model.lifecycle ?? "suspect";
                  return (
                    <li key={key}>
                      <Badge tone={severity === "P0" ? "danger" : "warn"}>
                        {t(`avail.severity.${severity}`)}
                      </Badge>
                      <Badge tone={lifecycle === "delisted" ? "danger" : "warn"}>
                        {t(`avail.lifecycle.${lifecycle}`)}
                      </Badge>
                      <Badge tone="muted">
                        {t(`avail.reason.${model.reason}`)}
                      </Badge>
                      <span className="warn-text">
                        <span className="mono">{provider.provider}</span>
                        <span className="muted"> · </span>
                        {model.name ?? model.model}
                        {model.upstreamId !== model.model ? (
                          <span className="mono muted">
                            {" "}
                            ({model.upstreamId})
                          </span>
                        ) : null}
                        <span className="muted">
                          {" "}
                          · {t(`scope.${provider.scope}`)}
                        </span>
                        {(model.confirmations ?? 0) > 0 ? (
                          <span className="muted">
                            {" "}
                            ·{" "}
                            {t("avail.confirm")
                              .replace("{n}", String(model.confirmations ?? 0))
                              .replace(
                                "{total}",
                                lifecycle === "delisted"
                                  ? String(model.confirmations ?? 2)
                                  : "2",
                              )}
                          </span>
                        ) : null}
                        {model.replacement ? (
                          <span className="muted">
                            {" "}
                            ·{" "}
                            {t("avail.replacement").replace(
                              "{model}",
                              model.replacement,
                            )}
                          </span>
                        ) : null}
                      </span>
                      <button
                        type="button"
                        className="link-btn"
                        onClick={() => void disableMissing(provider, model)}
                        disabled={disabling !== null}
                      >
                        {disabling === key
                          ? t("avail.disabling")
                          : t("avail.disable")}
                      </button>
                    </li>
                  );
                })}
              </ul>
            )}
            {chainIssues.length > 0 ? (
              <div className="note-warn">
                <strong>
                  {t("avail.chainTitle").replace("{n}", String(chainIssues.length))}
                </strong>
                <ul className="warn-list avail-list">
                  {chainIssues.map((issue, index) => (
                    <li key={`${issue.chainId}:${issue.step}:${index}`}>
                      <Badge tone="warn">
                        {t(`avail.chainIssue.${issue.reason}`)}
                      </Badge>
                      <span className="warn-text">
                        {issue.chainName}
                        <span className="muted"> · </span>
                        <span className="mono">{issue.step}</span>
                      </span>
                    </li>
                  ))}
                </ul>
              </div>
            ) : null}
            {availabilityErrors.length > 0 ? (
              <p
                className="muted avail-errors"
                title={availabilityErrors
                  .map(
                    (item) =>
                      `${item.provider}: ${item.error ?? ""}`,
                  )
                  .join("\n")}
              >
                {t("avail.errors").replace(
                  "{n}",
                  String(availabilityErrors.length),
                )}
                {" · "}
                {availabilityErrors
                  .map((item) => item.provider)
                  .join("、")}
              </p>
            ) : null}
          </>
        ) : (
          <div className="avail-empty">
            <p className="hint">{t("avail.never")}</p>
            <button
              type="button"
              className="btn"
              onClick={onCheckAvailability}
              disabled={availabilityChecking}
            >
              {availabilityChecking ? t("avail.checking") : t("avail.run")}
            </button>
          </div>
        )}
        </div>
      </section>

      <section className="panel">
        <div className="panel-head">
          <h2>{t("avail.candidatesModuleTitle")}</h2>
          <div className="avail-actions">
            {candidates.length > 0 ? (
              <button
                type="button"
                className="btn small primary"
                onClick={() => void importAllCandidates()}
                disabled={importingCandidates}
                title={t("avail.candidatesImportHint")}
              >
                {importingCandidates
                  ? t("avail.candidatesImporting")
                  : t("avail.candidatesImport").replace(
                      "{n}",
                      String(candidates.length),
                    )}
              </button>
            ) : null}
          </div>
        </div>
        <div className="avail-scroll">
          {!checkedAtMs ? (
            <p className="hint">{t("avail.candidatesNever")}</p>
          ) : candidates.length === 0 ? (
            <div className="ok-row">{t("avail.candidatesEmpty")}</div>
          ) : (
            <>
              <p className="hint avail-meta">{t("avail.candidatesTitle")}</p>
              <ul className="warn-list avail-list">
                {candidates.map((candidate) => {
                  const tier =
                    candidate.tier === "flagship" || candidate.tier === "small"
                      ? candidate.tier
                      : "standard";
                  return (
                    <li key={candidate.key}>
                      <Badge tone={tier === "flagship" ? "accent" : "muted"}>
                        {t(`avail.candidate.${tier}`)}
                      </Badge>
                      <span className="warn-text">
                        <span className="mono">{candidate.provider}</span>
                        <span className="muted"> · </span>
                        {candidate.name ?? candidate.modelId}
                        {candidate.context ? (
                          <span className="muted">
                            {" "}
                            · {Math.round(candidate.context / 1000)}k ctx
                          </span>
                        ) : null}
                        {candidate.costInput != null ? (
                          <span className="muted">
                            {" "}
                            · ${candidate.costInput}/$
                            {candidate.costOutput ?? "?"} per M
                          </span>
                        ) : null}
                      </span>
                      {candidate.enabled ? (
                        candidate.autoImported ? (
                          <span className="candidate-auto-state">
                            <Badge tone="accent">
                              {t("avail.candidate.autoActivated")}
                            </Badge>
                            <button
                              type="button"
                              className="link-btn"
                              onClick={() => void reviewAutoCandidate(candidate)}
                              disabled={reviewingCandidate !== null}
                              title={t("avail.candidate.viewHint")}
                            >
                              {reviewingCandidate === candidate.key
                                ? t("avail.candidate.viewing")
                                : t("avail.candidate.view")}
                            </button>
                          </span>
                        ) : (
                          <span className="muted">
                            {t("avail.candidate.enabled")}
                          </span>
                        )
                      ) : (
                        <button
                          type="button"
                          className="link-btn"
                          onClick={() => void enableCandidate(candidate)}
                          disabled={enablingCandidate !== null}
                        >
                          {enablingCandidate === candidate.key
                            ? t("avail.candidate.enabling")
                            : t("avail.candidate.enable")}
                        </button>
                      )}
                    </li>
                  );
                })}
              </ul>
            </>
          )}
        </div>
      </section>

      <section className="panel">
        <div className="panel-head">
          <h2>{t("overview.effective")}</h2>
        </div>
        <div className="effective">
          <select
            className="default-model-select mono"
            value={currentDefault}
            onChange={(event) => void changeDefaultModel(event.target.value)}
            disabled={!defaultTarget || savingDefault}
            title={t("overview.defaultHint")}
          >
            <option value="">{t("overview.noDefaultOption")}</option>
            {currentDefault && !hasCurrentOption ? (
              <option value={currentDefault}>{currentDefault}</option>
            ) : null}
            {[...defaultGroups.entries()].map(([providerLabel, items]) => (
              <optgroup label={providerLabel} key={providerLabel}>
                {items.map((item) => (
                  <option value={item.value} key={item.value}>
                    {item.label}
                  </option>
                ))}
              </optgroup>
            ))}
          </select>
          {effective ? (
            <Badge tone={scopeTone(effective.file.scope)}>
              {t(`scope.${effective.file.scope}`)}
            </Badge>
          ) : null}
          {defaultTarget ? (
            <span
              className="mono muted effective-path"
              title={defaultTarget.file.path}
            >
              {shortPath(defaultTarget.file.path)}
            </span>
          ) : null}
          {savingDefault ? (
            <span className="muted">{t("overview.defaultSaving")}</span>
          ) : null}
        </div>
        <p className="hint">{t("overview.defaultHint")}</p>
      </section>

      <section className="panel">
        <div className="panel-head">
          <h2>{t("overview.configs")}</h2>
          <span className="muted">{configs.length}</span>
        </div>
        <div className="config-list">
          {configs.map((config) => (
            <article
              key={`${config.file.scope}:${config.file.path}`}
              className={`config-card ${config.file.exists ? "" : "config-missing"}`}
            >
              <div className="config-top">
                <Badge tone={scopeTone(config.file.scope)}>
                  {t(`scope.${config.file.scope}`)}
                </Badge>
                <Badge tone="muted">{config.file.format.toUpperCase()}</Badge>
                <Badge tone={config.schemaVersion === "v2" ? "ok" : "muted"}>
                  {t(`schema.${config.schemaVersion}`)}
                </Badge>
                {!config.file.exists ? (
                  <Badge tone="warn">{t("file.missing")}</Badge>
                ) : null}
                <span className="config-path mono" title={config.file.path}>
                  {shortPath(config.file.path)}
                </span>
              </div>

              <div className="config-meta">
                <span>
                  {config.stats.providerCount} {t("stat.providers")}
                </span>
                <span>
                  {config.stats.modelCount} {t("stat.models")}
                </span>
                <span>{formatBytes(config.file.size)}</span>
                <span>{config.file.exists ? formatTime(config.file.modifiedMs) : t("file.missingHint")}</span>
              </div>

              {config.parseError ? (
                <div className="inline-error">
                  <strong>{t("diag.parseError")}：</strong>
                  {config.parseError}
                </div>
              ) : null}

              {config.file.exists ? (
                <button
                  type="button"
                  className="link-btn"
                  onClick={() => onReveal(config.file.path)}
                >
                  {t("action.openFolder")}
                </button>
              ) : null}
            </article>
          ))}
        </div>
      </section>

      <section className="panel">
        <div className="panel-head">
          <h2>{t("overview.warnings")}</h2>
          <button type="button" className="link-btn" onClick={onDiagnostics}>
            {t("overview.viewAll")}
          </button>
        </div>
        {warnings.length === 0 ? (
          <div className="ok-row">{t("overview.noWarnings")}</div>
        ) : (
          <ul className="warn-list">
            {warnings.slice(0, 4).map((warning, index) => (
              <li key={`${warning.file}:${warning.code}:${index}`}>
                <Badge tone={levelTone(warning.level)}>
                  {t(`level.${warning.level}`)}
                </Badge>
                <span className="warn-text">{warning.message}</span>
                <span className="mono muted warn-file">{shortPath(warning.file)}</span>
              </li>
            ))}
          </ul>
        )}
        {errors.length > 0 ? (
          <div className="inline-error" style={{ marginTop: 12 }}>
            {errors.length} {t("diag.parseError")}
          </div>
        ) : null}
      </section>
    </div>
  );
}
