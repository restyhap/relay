import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  DragDropContext,
  Draggable,
  Droppable,
  type DraggableProvided,
  type DraggableStateSnapshot,
  type DropResult,
} from "@hello-pangea/dnd";
import {
  aiFreeAudit,
  clearProbeCache,
  confirmAction,
  deleteProviderSecret,
  disableModel,
  exportSecretToFile,
  hideUnselectedModels,
  probeProvider,
  providerRetestSnapshot,
  removeModel,
  removeProvider,
  reorderModels,
  reorderProviders,
  saveModelSelection,
  saveProviderSecret,
  startProviderRetest,
  startFreeCheck,
  auditModels,
  syncProviderCatalog,
} from "../api";
import type {
  ConfigSummary,
  FreeCheckEvent,
  ModelRetestCheck,
  ProbeResult,
  ProviderRetestEvent,
  ProviderRetestReport,
  ProviderSummary,
  RetestProgress,
} from "../types";
import { isTauri } from "../api";
import { formatTime, shortPath, providerDisplayName } from "../format";
import { useToast, useToastMessage } from "./Toast";
import { probeFailure } from "../probeFailure";
import { withTimeout } from "../withTimeout";
import { arrayMove } from "../reorder";
import { DragRegistryContext, type DragHandler } from "../dragRegistry";
import { Badge } from "./Badge";
import { Modal } from "./Modal";
import { ModelTable } from "./ModelTable";

function authTone(auth: string) {
  if (auth === "plain") return "warn";
  if (auth === "file-ref" || auth === "env-ref" || auth === "vault") return "ok";
  if (auth === "header") return "accent";
  return "muted";
}

function scopeTone(scope: string) {
  return scope === "project" ? "ok" : scope === "env" ? "warn" : "accent";
}

/// OpenCode (v2.4.2) hard-pins `opencode-go` first and `opencode` second in the
/// `/models` picker, regardless of their `name`, so neither can be dragged.
/// Every other provider is user-orderable and takes part in `NN |` numbering.
const PINNED_PROVIDER_IDS: string[] = ["opencode-go", "opencode"];

function pinnedRank(providerId: string): number | null {
  const index = PINNED_PROVIDER_IDS.indexOf(providerId);
  return index === -1 ? null : index;
}

function orderRank(name: string | null): number | null {
  const match = /^\s*(\d{1,3})\s*\|/.exec(name ?? "");
  return match ? Number(match[1]) : null;
}

function compareProviders(
  left: ProviderSummary,
  right: ProviderSummary,
): number {
  const leftPinned = pinnedRank(left.id);
  const rightPinned = pinnedRank(right.id);
  if (leftPinned != null && rightPinned != null) {
    return leftPinned - rightPinned;
  }
  if (leftPinned != null) return -1;
  if (rightPinned != null) return 1;
  const leftRank = orderRank(left.name);
  const rightRank = orderRank(right.name);
  if (leftRank != null && rightRank != null && leftRank !== rightRank) {
    return leftRank - rightRank;
  }
  const leftName = (left.name ?? left.id).toLowerCase();
  const rightName = (right.name ?? right.id).toLowerCase();
  return leftName.localeCompare(rightName) || left.id.localeCompare(right.id);
}

export function Providers({
  configs,
  t,
  onApplied,
  vaultOnly,
  onAdopt,
}: {
  configs: ConfigSummary[];
  t: (k: string) => string;
  onApplied: () => void;
  vaultOnly: string[];
  onAdopt: (id: string) => void;
}) {
  const [query, setQuery] = useState("");
  const [showDisabled, setShowDisabled] = useState(false);
  const [expanded, setExpanded] = useState<Record<string, boolean>>({});
  // Per-card "show disabled models" override; the page switch is only the default.
  const [modelExpanded, setModelExpanded] = useState<Record<string, boolean>>({});
  const [reordering, setReordering] = useState(false);
  const setReorderError = useToastMessage("danger");
  // Optimistic provider order per config path. The drop animation resolves
  // against the item's final DOM position, so the list must reorder *before*
  // the async backend write completes; otherwise the card snaps back to its old
  // slot and only then jumps to the new one.
  const [optimisticOrder, setOptimisticOrder] = useState<
    Record<string, string[]>
  >({});
  // Background free-model jobs: keyed by `configPath|providerId`. Jobs keep
  // running while the user navigates away and apply their result silently.
  const [freeJobs, setFreeJobs] = useState<
    Record<string, { jobId: string; done: number; total: number; finished: boolean }>
  >({});
  const pushToast = useToast();
  const [auditBusy, setAuditBusy] = useState(false);
  const setAuditNote = useToastMessage("ok");
  const setAuditError = useToastMessage("danger");

  function showFreeToast(tone: "ok" | "danger", text: string) {
    pushToast(tone, text);
  }

  /** Probe every enabled model once; permanently broken models (401/403/404/
   * 410, disabled upstream) are disabled in the config with a snapshot. */
  async function runConfigAudit() {
    const target = configs.find((config) => config.file.exists);
    if (!target) {
      setAuditError(t("models.noConfigHint"));
      return;
    }
    setAuditBusy(true);
    setAuditError(null);
    setAuditNote(null);
    try {
      const report = await auditModels(target.file.path, null, true);
      const disabled = report.disabled;
      const preview = disabled.slice(0, 6).join("、");
      setAuditNote(
        `${t("audit.done")} · OK ${report.ok}/${report.tested} · ${t(
          "audit.disabled",
        )} ${disabled.length}${disabled.length ? "：" + preview + (disabled.length > 6 ? "…" : "") : ""}`,
      );
      if (disabled.length) onApplied();
    } catch (err) {
      setAuditError(err instanceof Error ? err.message : String(err));
    } finally {
      setAuditBusy(false);
    }
  }

  /** Launch the silent background verification for one provider. The job keeps
   * running after navigation and applies verified results itself. */
  async function startProviderFreeCheck(
    configPath: string,
    providerId: string,
    total: number,
  ) {
    const jobKey = `${configPath}|${providerId}`;
    const existing = freeJobs[jobKey];
    if (existing && !existing.finished) {
      showFreeToast("ok", t("free.alreadyRunning"));
      return;
    }
    if (total > 40) {
      const proceed = await confirmAction(
        t("free.confirmLarge").replace("{n}", String(total)),
      );
      if (!proceed) return;
    }
    void (async () => {
      try {
        const jobId = await startFreeCheck(configPath, providerId);
        setFreeJobs((current) => ({
          ...current,
          [jobKey]: { jobId, done: 0, total, finished: false },
        }));
      } catch (err) {
        showFreeToast(
          "danger",
          `${t("free.failed")} · ${err instanceof Error ? err.message : String(err)}`,
        );
      }
    })();
  }

  // Model tables are nested inside the provider draggables; they register their
  // own drop handlers here so the single DragDropContext can route results.
  const modelHandlers = useRef(new Map<string, DragHandler>());
  const registerModelDrag = useCallback(
    (droppableId: string, handler: DragHandler) => {
      modelHandlers.current.set(droppableId, handler);
      return () => {
        modelHandlers.current.delete(droppableId);
      };
    },
    [],
  );
  const registryValue = useMemo(
    () => ({ register: registerModelDrag }),
    [registerModelDrag],
  );

  const q = query.trim().toLowerCase();

  const sections = useMemo(() => {
    return configs
      .map((config) => {
        const providers = config.providers
          .filter((provider) => provider.authOk !== false)
          .map((provider) => {
            const providerHit =
              !q ||
              provider.id.toLowerCase().includes(q) ||
              (provider.name ?? "").toLowerCase().includes(q);
            const models = provider.models.filter((model) => {
              // Keep disabled models in the payload; each card decides locally
              // whether to reveal them, so "显示全部" only affects its own card.
              if (!q || providerHit) return true;
              return (
                model.id.toLowerCase().includes(q) ||
                (model.name ?? "").toLowerCase().includes(q)
              );
            });
            return { provider, providerHit, models };
          })
          .filter((entry) => entry.providerHit || entry.models.length > 0);
        providers.sort((left, right) => compareProviders(left.provider, right.provider));

        // Apply a pending optimistic order (from a drop) so the DOM reorders
        // before the drop animation measures the dragged card. Only when not
        // searching, since reordering is disabled while a query is active.
        const pending = !q ? optimisticOrder[config.file.path] : undefined;
        if (pending) {
          const rank = new Map(pending.map((id, index) => [id, index]));
          providers.sort((left, right) => {
            const leftRank = rank.get(left.provider.id);
            const rightRank = rank.get(right.provider.id);
            if (leftRank != null && rightRank != null) return leftRank - rightRank;
            if (leftRank != null) return -1;
            if (rightRank != null) return 1;
            return 0;
          });
        }

        // The section counter follows the page-level switch (the per-card
        // override only affects that card's table).
        const modelCount = providers.reduce(
          (sum, entry) =>
            sum +
            entry.models.filter((model) => showDisabled || !model.disabled)
              .length,
          0,
        );
        return { config, providers, modelCount };
      })
      .filter((section) => section.providers.length > 0);
  }, [configs, q, showDisabled, optimisticOrder]);

  const totalProviders = sections.reduce(
    (sum, section) => sum + section.providers.length,
    0,
  );
  const totalModels = sections.reduce(
    (sum, section) => sum + section.modelCount,
    0,
  );

  function toggle(key: string) {
    setExpanded((prev) => ({ ...prev, [key]: !prev[key] }));
  }

  // Listen for background free-check progress/results. One listener for the
  // whole page; jobs continue even when the user navigates away.
  useEffect(() => {
    if (!isTauri()) return;
    let unlisten: (() => void) | null = null;
    let disposed = false;
    void import("@tauri-apps/api/event").then(({ listen }) =>
      listen<FreeCheckEvent>("free-check-event", (event) => {
        const payload = event.payload;
        const jobKey = `${payload.configPath}|${payload.providerId}`;
        setFreeJobs((current) => {
          const existing = current[jobKey];
          if (!existing) return current;
          return {
            ...current,
            [jobKey]: {
              ...existing,
              done: payload.done,
              total: payload.total,
              finished: payload.finished,
            },
          };
        });
        if (!payload.finished) return;
        if (payload.cancelled) {
          showFreeToast("ok", t("free.cancelled"));
          return;
        }
        if (payload.error) {
          showFreeToast("danger", `${t("free.failed")} · ${payload.error}`);
          return;
        }
        const report = payload.report;
        if (report) {
          const summary = t("free.toastSummary")
            .replace("{free}", String(report.free.length))
            .replace("{billed}", String(report.billed.length))
            .replace("{dead}", String(report.dead.length))
            .replace("{unknown}", String(report.unknown.length))
            .replace("{error}", String(report.errors.length));
          showFreeToast(
            report.billed.length + report.dead.length > 0 ? "danger" : "ok",
            `${summary}${
              report.unknown.length > 0 || report.errors.length > 0
                ? ` · ${t("free.aiSuggest")}`
                : ""
            }`,
          );
        }
        onApplied();
        // Clean up the finished job entry after a delay.
        window.setTimeout(() => {
          setFreeJobs((current) => {
            if (current[jobKey]?.finished !== true) return current;
            const next = { ...current };
            delete next[jobKey];
            return next;
          });
        }, 6000);
      }),
    ).then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [onApplied, t]);

  // Drop optimistic overrides once the real config order (written as `NN |`
  // prefixes) matches them, so later scans aren't fought by stale state.
  useEffect(() => {
    setOptimisticOrder((current) => {
      const paths = Object.keys(current);
      if (paths.length === 0) return current;
      let changed = false;
      const next = { ...current };
      for (const path of paths) {
        const config = configs.find((candidate) => candidate.file.path === path);
        const pending = current[path];
        if (!config) {
          delete next[path];
          changed = true;
          continue;
        }
        const real = config.providers
          .filter((provider) => provider.authOk !== false)
          .slice()
          .sort(compareProviders)
          .map((provider) => provider.id);
        if (
          real.length === pending.length &&
          real.every((id, index) => id === pending[index])
        ) {
          delete next[path];
          changed = true;
        }
      }
      return changed ? next : current;
    });
  }, [configs]);

  async function handleDragEnd(result: DropResult) {
    const { source, destination, type } = result;
    if (!destination) return;
    if (destination.droppableId !== source.droppableId) return;
    if (destination.index === source.index) return;

    // Nested model tables own their drop logic; route by droppable id.
    if (type === "MODEL") {
      modelHandlers.current.get(source.droppableId)?.(result);
      return;
    }

    const configPath = source.droppableId.replace(/^provider\|/, "");
    const section = sections.find(
      (candidate) => candidate.config.file.path === configPath,
    );
    if (!section) return;
    // Keep the pinned group first, then the dragged order for third parties.
    const pinned = section.providers
      .filter((entry) => pinnedRank(entry.provider.id) != null)
      .map((entry) => entry.provider.id);
    const movable = section.providers
      .filter((entry) => pinnedRank(entry.provider.id) == null)
      .map((entry) => entry.provider.id);
    const from = source.index - pinned.length;
    const to = Math.max(
      0,
      Math.min(movable.length - 1, destination.index - pinned.length),
    );
    if (from < 0 || from >= movable.length || from === to) return;
    const next = [...pinned, ...arrayMove(movable, from, to)];
    // Reorder locally first so the DOM moves before the backend write lands;
    // persist to the backend afterwards.
    setOptimisticOrder((current) => ({ ...current, [configPath]: next }));
    setReordering(true);
    setReorderError(null);
    try {
      await reorderProviders(configPath, next);
      onApplied();
    } catch (err) {
      setOptimisticOrder((current) => {
        const nextState = { ...current };
        delete nextState[configPath];
        return nextState;
      });
      setReorderError(err instanceof Error ? err.message : String(err));
    } finally {
      setReordering(false);
    }
  }

  return (
    <DragRegistryContext.Provider value={registryValue}>
      <DragDropContext onDragEnd={handleDragEnd}>
        <div className="stack">
          <div className="toolbar">
            <div className="search">
              <span className="search-icon" aria-hidden />
              <input
                value={query}
                onChange={(event) => setQuery(event.target.value)}
                placeholder={t("providers.search")}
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
        <label className="switch">
          <input
            type="checkbox"
            checked={showDisabled}
            onChange={(event) => setShowDisabled(event.target.checked)}
          />
          <span>{showDisabled ? t("providers.hideDisabled") : t("providers.showDisabled")}</span>
        </label>
        <button
          type="button"
          className="btn small"
          onClick={() => void runConfigAudit()}
          disabled={auditBusy}
          title={t("audit.hint")}
        >
          {auditBusy ? t("audit.running") : t("audit.action")}
        </button>
        <span className="muted toolbar-count">
          {totalProviders} {t("stat.providers")} · {totalModels} {t("stat.models")}
        </span>
        {!q ? (
          <span className="muted reorder-tip">
            {reordering
              ? t("providers.reordering")
              : t("providers.reorderTipPinned")}
          </span>
        ) : null}
      </div>


      {vaultOnly.length > 0 ? (
        <section className="panel">
          <div className="panel-head">
            <h2>{t("providers.vaultOnly")}</h2>
            <Badge tone="accent">{vaultOnly.length}</Badge>
          </div>
          <div className="key-list">
            {vaultOnly.map((id) => (
              <div className="key-row" key={id}>
                <span className="mono key-id">{id}</span>
                <Badge tone="ok">{t("auth.vault")}</Badge>
                <span className="muted">{t("providers.vaultOnlyHint")}</span>
                <button
                  type="button"
                  className="btn small"
                  onClick={() => onAdopt(id)}
                >
                  {t("providers.writeConfig")}
                </button>
              </div>
            ))}
          </div>
        </section>
      ) : null}

      {sections.length === 0 && vaultOnly.length === 0 ? (
        <div className="empty small">
          <h2>{t("providers.empty")}</h2>
          <p className="muted">{t("providers.subtitle")}</p>
        </div>
      ) : null}

      {sections.map(({ config, providers, modelCount }) => (
        <section className="panel" key={`${config.file.scope}:${config.file.path}`}>
          <div className="section-head">
            <Badge tone={scopeTone(config.file.scope)}>
              {t(`scope.${config.file.scope}`)}
            </Badge>
            <span className="mono section-path" title={config.file.path}>
              {shortPath(config.file.path)}
            </span>
            <span className="muted">
              {providers.length} {t("stat.providers")} · {modelCount} {t("stat.models")}
            </span>
            {config.parseError ? (
              <Badge tone="danger">{t("diag.parseError")}</Badge>
            ) : null}
          </div>

          {config.parseError ? (
            <div className="inline-error">{config.parseError}</div>
          ) : null}

          <Droppable droppableId={`provider|${config.file.path}`} type="PROVIDER">
            {(droppableProvided) => (
              <div
                className="provider-list"
                ref={droppableProvided.innerRef}
                {...droppableProvided.droppableProps}
              >
                {providers.map(({ provider, models }, index) => {
                  const isPinned = pinnedRank(provider.id) != null;
                  return (
                    <Draggable
                      key={provider.id}
                      draggableId={`${config.file.path}|${provider.id}`}
                      index={index}
                      isDragDisabled={Boolean(q) || isPinned}
                    >
                      {(draggableProvided, snapshot) => (
                        <ProviderCard
                          provider={provider}
                          models={models}
                          configPath={config.file.path}
                          open={
                            q
                              ? true
                              : Boolean(
                                  expanded[`${config.file.path}:${provider.id}`],
                                )
                          }
                          onToggle={() =>
                            toggle(`${config.file.path}:${provider.id}`)
                          }
                          onApplied={onApplied}
                          showDisabledGlobal={showDisabled}
                          showDisabledOverride={
                            modelExpanded[`${config.file.path}:${provider.id}`]
                          }
                          onToggleDisabled={() => {
                            const key = `${config.file.path}:${provider.id}`;
                            setModelExpanded((prev) => ({
                              ...prev,
                              [key]: !(prev[key] ?? showDisabled),
                            }));
                          }}
                          t={t}
                          reorderable={!q && !isPinned}
                          pinned={isPinned}
                          draggable={draggableProvided}
                          snapshot={snapshot}
                          freeJob={freeJobs[`${config.file.path}|${provider.id}`]}
                          onRunFreeCheck={() =>
                            startProviderFreeCheck(
                              config.file.path,
                              provider.id,
                              provider.enabledModelCount,
                            )
                          }
                        />
                      )}
                    </Draggable>
                  );
                })}
                {droppableProvided.placeholder}
              </div>
            )}
          </Droppable>
        </section>
      ))}
        </div>
      </DragDropContext>
    </DragRegistryContext.Provider>
  );
}

function ProviderCard({
  provider,
  models,
  configPath,
  open,
  onToggle,
  onApplied,
  showDisabledGlobal,
  onToggleDisabled,
  showDisabledOverride,
  t,
  reorderable,
  pinned,
  draggable,
  snapshot,
  freeJob,
  onRunFreeCheck,
}: {
  provider: ProviderSummary;
  models: ProviderSummary["models"];
  configPath: string;
  open: boolean;
  onToggle: () => void;
  onApplied: () => void;
  showDisabledGlobal: boolean;
  onToggleDisabled: () => void;
  showDisabledOverride: boolean | undefined;
  t: (k: string) => string;
  reorderable: boolean;
  pinned: boolean;
  draggable: DraggableProvided;
  snapshot: DraggableStateSnapshot;
  freeJob?: { jobId: string; done: number; total: number; finished: boolean };
  onRunFreeCheck: () => void;
}) {
  const [probing, setProbing] = useState(false);
  const [retestProgress, setRetestProgress] = useState<RetestProgress | null>(null);
  const [retestReport, setRetestReport] = useState<ProviderRetestReport | null>(null);
  const [retestLiveChecks, setRetestLiveChecks] = useState<
    Record<string, ModelRetestCheck>
  >({});
  const [retestError, setRetestError] = useState<string | null>(null);
  const [disablingModel, setDisablingModel] = useState<string | null>(null);
  const [removingModel, setRemovingModel] = useState<string | null>(null);
  const [aiBusy, setAiBusy] = useState(false);
  const pushToast = useToast();
  const onAppliedRef = useRef(onApplied);
  onAppliedRef.current = onApplied;
  const tRef = useRef(t);
  tRef.current = t;
  const [deleting, setDeleting] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [keyOpen, setKeyOpen] = useState(false);
  const [keyDraft, setKeyDraft] = useState("");
  const [keyBusy, setKeyBusy] = useState(false);
  const [keyPhase, setKeyPhase] = useState<"saving" | "testing" | null>(null);
  const setKeyError = useToastMessage("danger");
  const setActionError = useToastMessage("danger");
  const [selected, setSelected] = useState<Set<string>>(new Set());
  /** The enabled set as persisted in the config; used to disable "保存选择"
   * until the user actually changes something. */
  const [savedSelection, setSavedSelection] = useState<Set<string>>(new Set());
  const [savingSelection, setSavingSelection] = useState(false);
  const [showFreeOnly, setShowFreeOnly] = useState(false);
  const showDisabled = showDisabledOverride ?? showDisabledGlobal;
  const isFreeModel = (model: { costInput: number | null; costOutput: number | null }) =>
    model.costInput === 0 && model.costOutput === 0;
  const retestNewIds = useMemo(
    () =>
      new Set(
        (retestReport?.models ?? [])
          .filter((check) => check.origin === "new")
          .map((check) => check.model),
      ),
    [retestReport],
  );
  /** Ticking a model must always be possible, so disabled models are still
   * listed here; the card's own "显示全部" switch reveals them. Models newly
   * discovered and verified by the latest retest stay visible even while
   * disabled, so the user can inspect and enable them in the table. */
  const visibleModels = (
    showFreeOnly ? models.filter(isFreeModel) : models
  ).filter(
    (model) =>
      showDisabled || !model.disabled || retestNewIds.has(model.id),
  );
  const modelRetestChecks = useMemo(() => {
    const map = new Map<string, ModelRetestCheck>();
    if (probing) {
      for (const [id, check] of Object.entries(retestLiveChecks)) {
        map.set(id, check);
      }
    } else if (retestReport) {
      for (const check of retestReport.models) {
        map.set(check.model, check);
      }
    }
    return map;
  }, [probing, retestLiveChecks, retestReport]);
  const probingModelId =
    probing &&
    retestProgress?.phase === "probing" &&
    retestProgress.lastModel &&
    !retestLiveChecks[retestProgress.lastModel]
      ? retestProgress.lastModel
      : null;
  const hasPriceData = provider.models.some(
    (model) =>
      model.costInput != null ||
      model.costOutput != null ||
      model.costCacheRead != null,
  );
  const autoSyncStarted = useRef(false);
  const [metaSyncing, setMetaSyncing] = useState(false);

  function showToast(tone: "ok" | "danger", text: string) {
    pushToast(tone, text);
  }

  // Existing configs from older versions have no price metadata. Refresh once
  // on expand so the table matches the current provider catalog without asking
  // the user to press Test again.
  useEffect(() => {
    if (!open || autoSyncStarted.current) {
      return;
    }
    if (provider.modelCount > 0 && hasPriceData) {
      return;
    }
    autoSyncStarted.current = true;
    setMetaSyncing(true);
    void (async () => {
      try {
        await hideUnselectedModels(configPath, provider.id);
      } catch {
        // No built-in catalog or the CLI is unavailable.
      }
      try {
        await syncProviderCatalog(configPath, provider.id);
      } catch {
        // Provider not in models.dev, or the catalog is unreachable.
      }
      onApplied();
    })().finally(() => setMetaSyncing(false));
  }, [open, provider.modelCount, hasPriceData, configPath, provider.id, onApplied]);

  // 真实可用性验证由后端保护任务托管：监听进度、恢复上次结果，跨组件挂载不丢状态。
  useEffect(() => {
    if (!open || !isTauri()) return;
    let disposed = false;
    let unlisten: (() => void) | null = null;

    const handleRetestEvent = (payload: ProviderRetestEvent) => {
      if (payload.configPath !== configPath || payload.providerId !== provider.id) {
        return;
      }
      setRetestProgress({
        phase: payload.phase,
        done: payload.done,
        total: payload.total,
        lastModel: payload.lastModel,
        lastStatus: payload.lastStatus,
      });
      if (payload.check) {
        const check = payload.check;
        setRetestLiveChecks((current) => ({ ...current, [check.model]: check }));
      }
      if (!payload.finished) {
        setProbing(true);
        return;
      }
      setProbing(false);
      setRetestProgress(null);
      setRetestLiveChecks({});
      setRetestError(payload.error);
      if (payload.error) {
        showToast(
          "danger",
          `${tRef.current("retest.failed")} · ${payload.error}`,
        );
        return;
      }
      const report = payload.report;
      if (!report) return;
      setRetestReport(report);
      const summary = tRef.current("retest.toastSummary")
        .replace("{usable}", String(report.usable))
        .replace("{unusable}", String(report.unusable))
        .replace("{inconclusive}", String(report.inconclusive));
      showToast(
        report.unusable + report.inconclusive > 0 ? "danger" : "ok",
        summary,
      );
      if (report.modelsSynced || report.addedModels > 0) {
        onAppliedRef.current();
      }
    };

    void import("@tauri-apps/api/event")
      .then(({ listen }) =>
        listen<ProviderRetestEvent>("provider-retest-event", (event) => {
          handleRetestEvent(event.payload);
        }),
      )
      .then((fn) => {
        if (disposed) {
          fn();
          return;
        }
        unlisten = fn;
        return providerRetestSnapshot(configPath, provider.id).then((snapshot) => {
          if (disposed) return;
          setProbing(snapshot.running);
          setRetestProgress(snapshot.running ? snapshot.progress : null);
          setRetestLiveChecks({});
          if (snapshot.report) {
            setRetestReport(snapshot.report);
            setRetestError(null);
            // 任务可能在卡片折叠/页面离开期间完成并已把新模型写回配置，重开时刷新一次。
            if (snapshot.report.addedModels > 0) {
              onAppliedRef.current();
            }
          }
        });
      })
      .catch((err) => {
        console.warn("provider retest listener/snapshot failed", err);
      });

    return () => {
      disposed = true;
      unlisten?.();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, configPath, provider.id]);

  useEffect(() => {
    const enabled = new Set(
      provider.models
        .filter((model) => !model.disabled)
        .map((model) => model.id),
    );
    setSelected(new Set(enabled));
    setSavedSelection(new Set(enabled));
  }, [provider.models]);

  const selectionDirty =
    selected.size !== savedSelection.size ||
    [...selected].some((id) => !savedSelection.has(id));

  function toggleSelected(id: string) {
    setSelected((current) => {
      const next = new Set(current);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  }

  function selectAllModels() {
    setShowFreeOnly(false);
    setSelected(new Set(provider.models.map((model) => model.id)));
  }

  function invertSelection() {
    setSelected(
      new Set(
        provider.models
          .filter((model) => !selected.has(model.id))
          .map((model) => model.id),
      ),
    );
  }

  function resetSelection() {
    // Restore the last saved state; the config remains untouched until
    // "保存选择" is pressed.
    setSelected(new Set(savedSelection));
  }

  function selectFreeModels() {
    setShowFreeOnly(true);
    setSelected(
      new Set(
        provider.models
          .filter(isFreeModel)
          .map((model) => model.id),
      ),
    );
  }

  async function applySelection() {
    setSavingSelection(true);
    setActionError(null);
    try {
      const applied = new Set(selected);
      await withTimeout(
        saveModelSelection(configPath, provider.id, Array.from(applied)),
        15_000,
        t("probe.timeout"),
      );
      // Disable the button immediately; the rescan confirms the same set.
      setSavedSelection(applied);
      onApplied();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setSavingSelection(false);
    }
  }

  async function reorderModelsByIds(
    path: string,
    id: string,
    orderedIds: string[],
  ) {
    setActionError(null);
    try {
      await reorderModels(path, id, orderedIds);
      onApplied();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    }
  }

  function retestButtonLabel() {
    if (!probing) {
      return provider.modelCount > 0 ? t("probe.retest") : t("probe.models");
    }
    const phase = retestProgress?.phase;
    if (phase === "queued") return t("retest.queued");
    if (phase === "models") return t("retest.checkingModels");
    if (phase === "probing") {
      const done = retestProgress?.done ?? 0;
      const total = retestProgress?.total ?? provider.enabledModelCount;
      if (total > 0) {
        return t("retest.runningProgress")
          .replace("{done}", String(done))
          .replace("{total}", String(total));
      }
    }
    return t("retest.running");
  }

  async function disableUnusableModel(modelId: string) {
    if (disablingModel) return;
    setDisablingModel(modelId);
    setActionError(null);
    try {
      await disableModel(configPath, provider.id, modelId);
      setSelected((current) => {
        const next = new Set(current);
        next.delete(modelId);
        return next;
      });
      setSavedSelection((current) => {
        const next = new Set(current);
        next.delete(modelId);
        return next;
      });
      showToast("ok", t("retest.disabledToast").replace("{model}", modelId));
      onApplied();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setDisablingModel(null);
    }
  }

  async function removeUnlistedModel(modelId: string) {
    if (removingModel) return;
    setRemovingModel(modelId);
    setActionError(null);
    try {
      const removed = await removeModel(configPath, provider.id, modelId);
      setSelected((current) => {
        const next = new Set(current);
        next.delete(modelId);
        return next;
      });
      setSavedSelection((current) => {
        const next = new Set(current);
        next.delete(modelId);
        return next;
      });
      if (removed) {
        showToast("ok", t("retest.removedToast").replace("{model}", modelId));
      }
      onApplied();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setRemovingModel(null);
    }
  }

  async function runProbe() {
    if (probing) return;
    setActionError(null);
    setRetestError(null);
    setRetestLiveChecks({});
    setProbing(true);
    setRetestProgress({
      phase: "starting",
      done: 0,
      total: provider.enabledModelCount,
      lastModel: null,
      lastStatus: null,
    });
    try {
      await startProviderRetest(configPath, provider.id);
    } catch (err) {
      setProbing(false);
      setRetestProgress(null);
      setActionError(`${t("retest.failed")} · ${err instanceof Error ? err.message : String(err)}`);
      try {
        const snapshot = await providerRetestSnapshot(configPath, provider.id);
        setProbing(snapshot.running);
        setRetestProgress(snapshot.running ? snapshot.progress : null);
        if (snapshot.report) setRetestReport(snapshot.report);
      } catch (snapshotErr) {
        console.warn("provider retest snapshot failed", snapshotErr);
      }
    }
  }

  function keyFilePath(id: string) {
    return `~/.config/relay/keys/${id.trim() || "provider"}.key`;
  }

  function probeMessage(result: ProbeResult) {
    return probeFailure(result, t);
  }

  async function saveKey() {
    const secret = keyDraft.trim();
    if (!secret) {
      setKeyError(t("cred.needSecret"));
      return;
    }
    setKeyBusy(true);
    setKeyError(null);
    setKeyPhase("saving");
    try {
      await saveProviderSecret(provider.id, secret);
      await withTimeout(
        exportSecretToFile(provider.id, keyFilePath(provider.id)),
        10_000,
        t("probe.timeout"),
      ).catch(() => null);
      setKeyPhase("testing");
      const model =
        provider.models.find((item) => !item.disabled)?.id ??
        provider.models[0]?.id;
      const result = await withTimeout(
        probeProvider(
          configPath,
          provider.id,
          model ? "chat" : "models",
          model,
        ),
        20_000,
        t("probe.timeout"),
      );
      if (result.ok) {
        pushToast("ok", t("providers.keySaved"));
        setKeyOpen(false);
        setKeyDraft("");
        onApplied();
      } else {
        setKeyError(probeMessage(result));
      }
    } catch (err) {
      setKeyError(err instanceof Error ? err.message : String(err));
    } finally {
      setKeyPhase(null);
      setKeyBusy(false);
    }
  }

  async function runAiFreeAudit() {
    setAiBusy(true);
    try {
      const report = await aiFreeAudit(configPath, provider.id);
      if (report.raw) {
        pushToast(
          "danger",
          `${t("free.aiParseFailed")} · ${report.raw.slice(0, 120)}`,
        );
        return;
      }
      pushToast(
        report.free.length > 0 ? "ok" : "danger",
        `${t("free.aiDone")} · ${report.free.length} ${t("free.free")} / ${
          report.paid.length
        } ${t("free.paid")} / ${report.unknown.length} ${t("free.unknown")}` +
          (report.page ? ` · ${t("free.aiPage")}` : ""),
      );
      onApplied();
    } catch (err) {
      pushToast(
        "danger",
        `${t("free.aiFailed")} · ${err instanceof Error ? err.message : String(err)}`,
      );
    } finally {
      setAiBusy(false);
    }
  }

  async function deleteKey() {
    setConfirmDelete(false);
    setDeleting(true);
    setActionError(null);
    try {
      await deleteProviderSecret(provider.id);
      await removeProvider(configPath, provider.id);
      await clearProbeCache(configPath, provider.id);
      onApplied();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setDeleting(false);
    }
  }

  return (
    <article
      ref={draggable.innerRef}
      {...draggable.draggableProps}
      className={`provider ${open ? "open" : ""} ${
        provider.authOk === false ? "" : "configured"
      } ${snapshot.isDragging ? "dragging" : ""} ${pinned ? "pinned" : ""}`}
    >
      <div
        role="button"
        tabIndex={0}
        className={`provider-head ${reorderable ? "reorderable" : ""} ${
          pinned ? "pinned" : ""
        }`}
        {...draggable.dragHandleProps}
        onClick={onToggle}
        onKeyDown={(event) => {
          if (event.key === "Enter") {
            event.preventDefault();
            onToggle();
          }
        }}
        aria-expanded={open}
        title={
          pinned
            ? t("providers.pinnedTitle")
            : reorderable
              ? t("providers.reorderHint")
              : undefined
        }
      >
        <span className={`chev ${open ? "open" : ""}`} aria-hidden>
          ›
        </span>
        <span className="provider-title">
          <span className="mono provider-id">{provider.id}</span>
          {providerDisplayName(provider) ? (
            <span className="provider-name" title={providerDisplayName(provider) ?? undefined}>
              {providerDisplayName(provider)}
            </span>
          ) : null}
          {provider.id === "opencode" ? (
            <Badge tone="accent">{t("preset.ocConsole")}</Badge>
          ) : provider.id === "opencode-go" ? (
            <Badge tone="accent">{t("preset.ocGo")}</Badge>
          ) : null}
          {pinned ? <Badge tone="muted">{t("providers.pinned")}</Badge> : null}
        </span>
        <span className="provider-meta">
          {provider.authOk === false ||
          provider.auth === "none" ||
          provider.auth === "plain" ? (
            <Badge tone={authTone(provider.auth)} title={provider.authHint ?? undefined}>
              {t(`auth.${provider.auth}`)}
            </Badge>
          ) : null}
          {provider.authOk === false ? (
            <Badge tone="warn">{t("auth.refMissing")}</Badge>
          ) : null}
          <span
            className={`provider-count ${
              provider.enabledModelCount === 0
                ? "count-zero"
                : provider.enabledModelCount >= provider.modelCount
                  ? "count-full"
                  : "count-partial"
            }`}
            title={t("providers.countHint")}
          >
            <b>{provider.enabledModelCount}</b>
            <span className="provider-count-sep">/</span>
            {provider.modelCount}
            <span className="provider-count-label"> {t("providers.models")}</span>
          </span>
        </span>
      </div>

      {open ? (
        <div className="provider-body">
          <div className="provider-actions">
            <button
              type="button"
              className="btn small"
              onClick={() => void runProbe()}
              disabled={probing}
              title={t("retest.buttonHint")}
            >
              {retestButtonLabel()}
            </button>
            <button
              type="button"
              className="btn small"
              onClick={onRunFreeCheck}
              disabled={probing || Boolean(freeJob && !freeJob.finished)}
              title={t("free.buttonHint")}
            >
              {freeJob && !freeJob.finished
                ? `${t("free.background")} ${freeJob.done}/${freeJob.total || provider.modelCount}`
                : t("free.checkButton")}
            </button>
            <button
              type="button"
              className="btn small"
              onClick={() => void runAiFreeAudit()}
              disabled={aiBusy || probing}
              title={t("free.aiHint")}
            >
              {aiBusy ? t("misc.testing") : t("free.aiButton")}
            </button>
            {provider.authOk !== false &&
            (provider.auth === "vault" ||
              (provider.auth === "file-ref" &&
                (provider.authRef ?? "").includes("/.config/relay/keys/"))) ? (
              <>
                <button
                  type="button"
                  className="btn small"
                  onClick={() => {
                    setKeyError(null);
                    setKeyDraft("");
                    setKeyOpen(true);
                  }}
                  disabled={deleting || probing}
                >
                  {t("providers.setKey")}
                </button>
                <button
                  type="button"
                  className="btn small danger"
                  onClick={() => setConfirmDelete(true)}
                  disabled={deleting || probing}
                >
                  {deleting ? t("misc.deleting") : t("providers.deleteKey")}
                </button>
              </>
            ) : null}
          </div>

          {probing || retestError || retestReport ? (
            <div className="retest-panel">
              {probing ? (
                <div className="retest-progress">
                  <strong>{t("retest.running")}</strong>
                  <span className="muted">
                    {retestProgress?.phase === "queued"
                      ? t("retest.queuedHint")
                      : retestProgress?.phase === "models"
                        ? t("retest.checkingModelsHint")
                        : retestProgress?.phase === "probing" &&
                            retestProgress.lastModel
                          ? t("retest.currentModel").replace(
                              "{model}",
                              retestProgress.lastModel,
                            )
                          : t("retest.guardHint")}
                  </span>
                </div>
              ) : null}
              {retestError ? (
                <div className="inline-error">{retestError}</div>
              ) : null}
              {retestReport ? (
                <RetestReportPanel
                  report={retestReport}
                  enabledModels={provider.models
                    .filter((model) => !model.disabled)
                    .map((model) => model.id)}
                  t={t}
                />
              ) : null}
            </div>
          ) : null}

          {provider.modelCount > 0 ? (
            <div className="model-select-bar">
              <div className="model-select-actions">
                <button type="button" className="btn small" onClick={selectAllModels}>
                  {t("models.selectAll")}
                </button>
                <button type="button" className="btn small" onClick={invertSelection}>
                  {t("models.invert")}
                </button>
                <button
                  type="button"
                  className="btn small"
                  onClick={selectFreeModels}
                  disabled={!hasPriceData}
                >
                  {t("models.freeOnly")}
                </button>
                <button
                  type="button"
                  className="btn small"
                  onClick={() => {
                    setShowFreeOnly(false);
                    onToggleDisabled();
                  }}
                >
                  {showDisabled ? t("models.showEnabled") : t("models.showAll")}
                </button>
              </div>
              <div className="model-select-hint muted">
                {metaSyncing
                  ? t("models.metaSyncing")
                  : !hasPriceData
                    ? t("models.noPriceData")
                    : selected.size === 0
                      ? t("models.noSelection")
                      : null}
              </div>
              <div className="model-select-summary">
                <span className="muted">
                  {selected.size} / {provider.modelCount}
                </span>
                <button
                  type="button"
                  className="btn small"
                  onClick={resetSelection}
                  disabled={savingSelection || !selectionDirty}
                  title={t("models.resetHint")}
                >
                  {t("models.resetSelection")}
                </button>
                <button
                  type="button"
                  className="btn small primary"
                  onClick={() => void applySelection()}
                  disabled={
                    savingSelection || selected.size === 0 || !selectionDirty
                  }
                >
                  {savingSelection
                    ? t("misc.saving")
                    : t("models.applySelection")}
                </button>
              </div>
            </div>
          ) : null}

          {visibleModels.length > 0 ? (
            <ModelTable
              models={visibleModels}
              t={t}
              selectable
              selected={selected}
              onToggle={toggleSelected}
              retestChecks={modelRetestChecks}
              probingModelId={probingModelId}
              disablingModelId={disablingModel}
              onDisableModel={(modelId) => void disableUnusableModel(modelId)}
              removingModelId={removingModel}
              onRemoveModel={(modelId) => void removeUnlistedModel(modelId)}
              droppableId={`model|${configPath}|${provider.id}`}
              reorderable={!showFreeOnly}
              onReorder={
                provider.modelCount > 1
                  ? (orderedIds) =>
                      void reorderModelsByIds(configPath, provider.id, orderedIds)
                  : undefined
              }
            />
          ) : (
            <div className="muted pad">
              {showFreeOnly
                ? t("models.noFreeModels")
                : t("providers.noModels")}
            </div>
          )}
        </div>
      ) : null}

      {keyOpen ? (
        <Modal
          title={`${t("providers.setKeyTitle")} · ${provider.id}`}
          subtitle={t("providers.setKeyHint")}
          onClose={() => {
            if (!keyBusy) setKeyOpen(false);
          }}
          footer={
            <>
              <button
                type="button"
                className="btn"
                onClick={() => setKeyOpen(false)}
                disabled={keyBusy}
              >
                {t("action.cancel")}
              </button>
              <button
                type="button"
                className="btn primary"
                onClick={() => void saveKey()}
                disabled={keyBusy || !keyDraft.trim()}
              >
                {keyBusy
                  ? keyPhase === "testing"
                    ? t("misc.testing")
                    : t("misc.saving")
                  : t("providers.saveKeyTest")}
              </button>
            </>
          }
        >
          <label className="field">
            <span>{t("cred.secret")}</span>
            <input
              type="password"
              value={keyDraft}
              onChange={(event) => {
                setKeyDraft(event.target.value);
                setKeyError(null);
              }}
              placeholder={t("cred.placeholder")}
              autoComplete="off"
              spellCheck={false}
              autoFocus
            />
          </label>
          <p className="hint">
            {t("providers.keyFileHint")}{" "}
            <span className="mono">{keyFilePath(provider.id)}</span>
          </p>
        </Modal>
      ) : null}

      {confirmDelete ? (
        <Modal
          title={t("providers.deleteKeyTitle")}
          onClose={() => setConfirmDelete(false)}
          footer={
            <>
              <button
                type="button"
                className="btn"
                onClick={() => setConfirmDelete(false)}
              >
                {t("action.cancel")}
              </button>
              <button
                type="button"
                className="btn danger"
                onClick={() => void deleteKey()}
                disabled={deleting}
              >
                {deleting ? t("misc.deleting") : t("providers.deleteKey")}
              </button>
            </>
          }
        >
          <p>{t("providers.confirmDeleteKey")}</p>
        </Modal>
      ) : null}

    </article>
  );
}

function RetestReportPanel({
  report,
  enabledModels,
  t,
}: {
  report: ProviderRetestReport;
  enabledModels: string[];
  t: (k: string) => string;
}) {
  const testedIds = new Set(report.models.map((check) => check.model));
  const stale = enabledModels.some((id) => !testedIds.has(id));
  const testedNew = report.models.filter(
    (check) => check.origin === "new",
  ).length;
  const testedEnabled = report.total - testedNew;

  return (
    <div className="retest-report">
      <div className="retest-report-head">
        <strong title={t("retest.guardHint")}>{t("retest.title")}</strong>
        <span className="muted">
          {t("retest.last").replace(
            "{time}",
            formatTime(report.checkedAt * 1000),
          )}
        </span>
        <Badge tone={report.usable > 0 ? "ok" : "muted"}>
          {`${t("retest.status.usable")} ${report.usable}`}
        </Badge>
        <Badge tone={report.unusable > 0 ? "danger" : "muted"}>
          {`${t("retest.status.unusable")} ${report.unusable}`}
        </Badge>
        <Badge tone={report.inconclusive > 0 ? "warn" : "muted"}>
          {`${t("retest.status.inconclusive")} ${report.inconclusive}`}
        </Badge>
      </div>
      <p className="hint retest-meta-line">
        {t("retest.coverage")
          .replace("{total}", String(report.total))
          .replace("{enabled}", String(testedEnabled))
          .replace("{new}", String(testedNew))}
        {report.skippedDisabled > 0
          ? ` · ${t("retest.skippedDisabled").replace(
              "{n}",
              String(report.skippedDisabled),
            )}`
          : ""}
      </p>
      <p className="hint retest-meta-line">
        {report.modelsOk
          ? t("retest.modelsOk").replace("{n}", String(report.modelsCount ?? 0))
          : report.modelsError
            ? t("retest.modelsFailed").replace("{error}", report.modelsError)
            : t("retest.modelsSkipped")}
      </p>
      {report.modelsSynced && report.addedModels > 0 ? (
        <p className="hint retest-meta-line">
          {t("retest.synced").replace("{n}", String(report.addedModels))}
        </p>
      ) : null}
      {report.syncError ? (
        <p className="hint retest-warn-line">
          {t("retest.syncFailed").replace("{error}", report.syncError)}
        </p>
      ) : null}
      {report.waitedForGuard ? (
        <p className="hint retest-meta-line">{t("retest.waitedGuard")}</p>
      ) : null}
      {stale ? (
        <p className="hint retest-warn-line">{t("retest.stale")}</p>
      ) : null}
      {report.total === 0 ? (
        <p className="hint retest-meta-line">
          {report.modelsOk ? t("retest.noEnabledOk") : t("retest.noEnabledFailed")}
        </p>
      ) : null}
    </div>
  );
}
