import { useCallback, useEffect, useMemo, useState } from "react";
import {
  applyConversion,
  clearRequestDiag,
  confirmAction,
  ensureProviders,
  getRequestDiag,
  ignorePermanentWarnings,
  ignoreRequestDiag,
  previewConversion,
  restorePermanentIssues,
  restorePermanentWarnings,
  restoreRequestDiag,
  validateConfig,
} from "../api";
import { useToastMessage } from "./Toast";
import type {
  ConfigSummary,
  ConversionPreview,
  DiagModelRow,
  DiagSnapshot,
  PermanentIgnores,
  SchemaReport,
  Warning,
} from "../types";
import { formatTime, shortPath } from "../format";
import {
  broadcastPermanentIgnores,
  isWarningIgnored,
} from "../permanentIgnores";
import { Badge } from "./Badge";
import { DiagOverview } from "./DiagOverview";
import { Modal } from "./Modal";
import { openQuickFixIssues, QuickFixes } from "./QuickFixes";
import { RequestDiag } from "./RequestDiag";

function levelTone(level: string) {
  return level === "error" ? "danger" : level === "warn" ? "warn" : "accent";
}

function scopeTone(scope: string) {
  return scope === "project" ? "ok" : scope === "env" ? "warn" : "accent";
}

export type DiagView = "overview" | "fixes" | "requests" | "configs";

const DIAG_TABS: Array<{ view: DiagView; label: string }> = [
  { view: "overview", label: "diag.tab.overview" },
  { view: "fixes", label: "diag.tab.fixes" },
  { view: "requests", label: "diag.tab.requests" },
  { view: "configs", label: "diag.tab.configs" },
];

export function Diagnostics({
  configs,
  permanent,
  onPermanentChange,
  t,
  onApplied,
  view,
  onViewChange,
}: {
  configs: ConfigSummary[];
  permanent: PermanentIgnores | null;
  onPermanentChange: (next: PermanentIgnores) => void;
  t: (k: string) => string;
  onApplied: () => void;
  view: DiagView;
  onViewChange: (view: DiagView) => void;
}) {
  const [diag, setDiag] = useState<DiagSnapshot | null>(null);
  const [diagError, setDiagError] = useState<string | null>(null);
  const [diagBusy, setDiagBusy] = useState(false);
  const setDiagNotice = useToastMessage("ok");

  const loadDiag = useCallback(async () => {
    try {
      const next = await getRequestDiag(200);
      setDiag(next);
      setDiagError(null);
      window.dispatchEvent(
        new CustomEvent("relay:request-diag", {
          detail: next.summary.totals.affectedModels,
        }),
      );
    } catch (err) {
      setDiagError(err instanceof Error ? err.message : String(err));
    }
  }, []);

  const handleIgnore = useCallback(
    async (models: string[], ignored: boolean) => {
      setDiagBusy(true);
      try {
        const next = ignored
          ? await ignoreRequestDiag(models)
          : await restoreRequestDiag(models);
        setDiag(next);
        setDiagNotice(
          ignored ? t("reqdiag.ignoredDone") : t("reqdiag.restoredDone"),
        );
        window.setTimeout(() => setDiagNotice(null), 2500);
        window.dispatchEvent(
          new CustomEvent("relay:request-diag", {
            detail: next.summary.totals.affectedModels,
          }),
        );
      } catch (err) {
        setDiagError(err instanceof Error ? err.message : String(err));
      } finally {
        setDiagBusy(false);
      }
    },
    [t],
  );

  const applyPermanent = useCallback(
    (next: PermanentIgnores) => {
      onPermanentChange(next);
      broadcastPermanentIgnores(next);
    },
    [onPermanentChange],
  );

  /** Restore whatever hid this row: a per-model dismiss, a permanent
   * provider+kind ignore, or both. */
  const handleRestoreRow = useCallback(
    async (row: DiagModelRow) => {
      setDiagBusy(true);
      try {
        let next: DiagSnapshot | null = null;
        let permanentNext: PermanentIgnores | null = null;
        if (row.ignoredBy.includes("model")) {
          next = await restoreRequestDiag([row.model]);
        }
        if (row.ignoredBy.includes("issue") && row.ignoredKind) {
          permanentNext = await restorePermanentIssues([
            { provider: row.provider, kind: row.ignoredKind },
          ]);
          applyPermanent(permanentNext);
          next = await getRequestDiag(200);
        }
        if (next) {
          setDiag(next);
          window.dispatchEvent(
            new CustomEvent("relay:request-diag", {
              detail: next.summary.totals.affectedModels,
            }),
          );
        }
        setDiagNotice(t("reqdiag.restoredDone"));
        window.setTimeout(() => setDiagNotice(null), 2500);
      } catch (err) {
        setDiagError(err instanceof Error ? err.message : String(err));
      } finally {
        setDiagBusy(false);
      }
    },
    [applyPermanent, t],
  );

  const [warningBusy, setWarningBusy] = useState<string | null>(null);
  const setWarningError = useToastMessage("danger");
  const [showIgnoredWarnings, setShowIgnoredWarnings] = useState<Set<string>>(
    new Set(),
  );

  function toggleShownWarnings(path: string) {
    setShowIgnoredWarnings((current) => {
      const next = new Set(current);
      if (next.has(path)) next.delete(path);
      else next.add(path);
      return next;
    });
  }

  async function toggleWarningIgnore(
    path: string,
    warning: Warning,
    ignore: boolean,
  ) {
    const busyKey = `${path}|${warning.code}|${warning.subject ?? ""}`;
    setWarningBusy(busyKey);
    setWarningError(null);
    try {
      const key = {
        path,
        code: warning.code,
        subject: warning.subject ?? null,
      };
      const next = ignore
        ? await ignorePermanentWarnings([key])
        : await restorePermanentWarnings([key]);
      applyPermanent(next);
      setDiagNotice(
        ignore ? t("diag.warningIgnoredDone") : t("diag.warningRestoredDone"),
      );
      window.setTimeout(() => setDiagNotice(null), 2500);
    } catch (err) {
      setWarningError(err instanceof Error ? err.message : String(err));
    } finally {
      setWarningBusy(null);
    }
  }

  // Live view: chain requests can arrive at any time. The page only mounts
  // while it is the active tab, so polling stops on navigation.
  useEffect(() => {
    void loadDiag();
    const timer = window.setInterval(() => {
      void loadDiag();
    }, 5000);
    return () => window.clearInterval(timer);
  }, [loadDiag]);

  async function refreshDiag() {
    setDiagBusy(true);
    await loadDiag();
    setDiagBusy(false);
  }

  async function clearDiag() {
    if (!(await confirmAction(t("reqdiag.clearConfirm")))) return;
    setDiagBusy(true);
    setDiagError(null);
    try {
      const next = await clearRequestDiag();
      setDiag(next);
      window.dispatchEvent(
        new CustomEvent("relay:request-diag", {
          detail: next.summary.totals.affectedModels,
        }),
      );
    } catch (err) {
      setDiagError(err instanceof Error ? err.message : String(err));
    } finally {
      setDiagBusy(false);
    }
  }

  const [reports, setReports] = useState<Record<string, SchemaReport>>({});
  const [loadingPath, setLoadingPath] = useState<string | null>(null);
  const [schemaError, setSchemaError] = useState<{
    path: string;
    message: string;
  } | null>(null);
  const [fixing, setFixing] = useState<string | null>(null);
  const setFixNote = useToastMessage("ok");
  const setFixError = useToastMessage("danger");
  const [conversion, setConversion] = useState<ConversionPreview | null>(null);
  const [converting, setConverting] = useState(false);
  const setConvertNote = useToastMessage("ok");
  const setConvertError = useToastMessage("danger");

  const tabCounts: Record<DiagView, number> = useMemo(() => {
    const fixes = openQuickFixIssues(diag, permanent).length;
    const requests = diag?.summary.totals.affectedModels ?? 0;
    const warnings = configs.reduce(
      (sum, config) =>
        sum +
        config.warnings.filter(
          (warning) =>
            !isWarningIgnored(permanent, config.file.path, warning),
        ).length +
        (config.parseError ? 1 : 0),
      0,
    );
    return { overview: 0, fixes, requests, configs: warnings };
  }, [configs, diag, permanent]);

  async function openConversion(path: string) {
    setConverting(true);
    setConvertError(null);
    setConvertNote(null);
    try {
      setConversion(await previewConversion(path, "v2"));
    } catch (err) {
      setConvertError(err instanceof Error ? err.message : String(err));
    } finally {
      setConverting(false);
    }
  }

  async function confirmConversion() {
    if (!conversion) return;
    setConverting(true);
    setConvertError(null);
    try {
      const result = await applyConversion(
        conversion.path,
        "v2",
        conversion.beforeHash,
      );
      setConversion(null);
      setConvertNote(
        result.changed
          ? `${t("diag.convertDone")}${result.snapshotId ? ` · ${result.snapshotId}` : ""}`
          : t("diag.convertNoChange"),
      );
      onApplied();
    } catch (err) {
      setConvertError(err instanceof Error ? err.message : String(err));
    } finally {
      setConverting(false);
    }
  }

  async function fixProviders(path: string) {
    setFixing(path);
    setFixError(null);
    setFixNote(null);
    try {
      const changed = await ensureProviders(path);
      setFixNote(changed ? t("diag.ensureDone") : t("diag.ensureNoop"));
      onApplied();
    } catch (err) {
      setFixError(err instanceof Error ? err.message : String(err));
    } finally {
      setFixing(null);
    }
  }

  async function runSchema(path: string) {
    setLoadingPath(path);
    setSchemaError(null);
    try {
      const report = await validateConfig(path);
      setReports((prev) => ({ ...prev, [path]: report }));
    } catch (err) {
      setSchemaError({
        path,
        message: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setLoadingPath(null);
    }
  }

  return (
    <div className="stack">
      <div className="subtabs diag-tabs" role="tablist">
        {DIAG_TABS.map((item) => {
          const count = tabCounts[item.view];
          return (
          <button
            key={item.view}
            type="button"
            role="tab"
            aria-selected={view === item.view}
            className={view === item.view ? "active" : ""}
            onClick={() => onViewChange(item.view)}
          >
            {t(item.label)}
            {count > 0 ? <span className="subtab-count">{count}</span> : null}
          </button>
          );
        })}
      </div>

      {view === "fixes" ? (
        <QuickFixes
          configs={configs}
          snapshot={diag}
          permanent={permanent}
          onPermanentChange={applyPermanent}
          t={t}
          onApplied={onApplied}
          onRefresh={refreshDiag}
        />
      ) : null}

      {view === "requests" ? (
        <RequestDiag
          snapshot={diag}
          error={diagError}
          busy={diagBusy}
          onRefresh={() => void refreshDiag()}
          onClear={() => void clearDiag()}
          onIgnore={(row) => void handleIgnore([row.model], true)}
          onRestore={(row) => void handleRestoreRow(row)}
          t={t}
        />
      ) : null}

      {view === "overview" ? (
        <DiagOverview
          configs={configs}
          permanent={permanent}
          snapshot={diag}
          onOpenTab={(tab) =>
            onViewChange(tab === "fixes" ? "fixes" : tab === "requests" ? "requests" : "configs")
          }
          t={t}
        />
      ) : null}

      {view === "configs" ? (
        <>
          {configs.map((config) => (
        <section
          className="panel"
          key={`${config.file.scope}:${config.file.path}`}
        >
          <div className="section-head">
            <Badge tone={scopeTone(config.file.scope)}>
              {t(`scope.${config.file.scope}`)}
            </Badge>
            <span className="mono section-path" title={config.file.path}>
              {shortPath(config.file.path)}
            </span>
            <Badge tone={config.schemaVersion === "v2" ? "ok" : "muted"}>
              {t(`schema.${config.schemaVersion}`)}
            </Badge>
            {config.schema ? (
              <span className="mono muted schema-url" title={config.schema}>
                {config.schema}
              </span>
            ) : null}
          </div>

          {config.parseError ? (
            <div className="inline-error">
              <strong>{t("diag.parseError")}：</strong>
              {config.parseError}
            </div>
          ) : null}

          <div className="schema-block">
            <div className="schema-head">
              <h3 className="subhead">{t("schema.title")}</h3>
              <button
                type="button"
                className="btn small"
                onClick={() => void runSchema(config.file.path)}
                disabled={loadingPath !== null || !config.file.exists}
              >
                {loadingPath === config.file.path
                  ? t("schema.running")
                  : t("schema.run")}
              </button>
            </div>
            {reports[config.file.path] ? (
              <div className="schema-report">
                <div className="schema-line">
                  <Badge
                    tone={reports[config.file.path].ok ? "ok" : "danger"}
                  >
                    {reports[config.file.path].ok
                      ? t("schema.ok")
                      : t("schema.failed")}
                  </Badge>
                  <Badge tone="muted">
                    {t(`schema.source.${reports[config.file.path].source}`)}
                  </Badge>
                  <span className="muted">
                    {formatTime(
                      reports[config.file.path].fetchedAt
                        ? reports[config.file.path].fetchedAt! * 1000
                        : null,
                    )}
                  </span>
                  <span className="muted">
                    {reports[config.file.path].errorCount} {t("schema.errors")}
                  </span>
                </div>
                {reports[config.file.path].note ? (
                  <p className="hint">{reports[config.file.path].note}</p>
                ) : null}
                {reports[config.file.path].errors.length > 0 ? (
                  <ul className="schema-errors">
                    {reports[config.file.path].errors.map((issue, index) => (
                      <li key={`${issue.path}:${index}`}>
                        <span className="mono schema-path">
                          {issue.path || "/"}
                        </span>
                        <span>{issue.message}</span>
                      </li>
                    ))}
                  </ul>
                ) : null}
              </div>
            ) : null}
            {schemaError?.path === config.file.path ? (
              <div className="inline-error">{schemaError.message}</div>
            ) : null}
          </div>

          {config.schemaVersion === "v1" ? (
            <div className="convert-row">
              <button
                type="button"
                className="btn small"
                onClick={() => void openConversion(config.file.path)}
                disabled={converting || !config.file.exists}
              >
                {converting ? t("misc.loading") : t("diag.convertV2")}
              </button>
              <span className="muted convert-hint">{t("diag.convertV2Hint")}</span>
            </div>
          ) : null}

          {(() => {
            const ignoredWarnings = config.warnings.filter((warning) =>
              isWarningIgnored(permanent, config.file.path, warning),
            );
            const visibleWarnings = config.warnings.filter(
              (warning) =>
                !isWarningIgnored(permanent, config.file.path, warning),
            );
            const showIgnored = showIgnoredWarnings.has(config.file.path);
            const shownWarnings = showIgnored
              ? [...visibleWarnings, ...ignoredWarnings]
              : visibleWarnings;
            return (
              <>
                <h3 className="subhead">
                  {t("diag.warnings")}
                  <span className="muted">{visibleWarnings.length}</span>
                  {ignoredWarnings.length > 0 ? (
                    <button
                      type="button"
                      className="link-btn"
                      onClick={() => toggleShownWarnings(config.file.path)}
                    >
                      {showIgnored
                        ? t("diag.hideIgnoredWarnings")
                        : t("diag.showIgnoredWarnings").replace(
                            "{n}",
                            String(ignoredWarnings.length),
                          )}
                    </button>
                  ) : null}
                </h3>
                {shownWarnings.length === 0 ? (
                  <div className="ok-row">{t("diag.clear")}</div>
                ) : (
                  <ul className="diag-list">
                    {shownWarnings.map((warning, index) => {
                      const ignored = isWarningIgnored(
                        permanent,
                        config.file.path,
                        warning,
                      );
                      const busyKey = `${config.file.path}|${warning.code}|${
                        warning.subject ?? ""
                      }`;
                      const busy = warningBusy === busyKey;
                      return (
                        <li
                          key={`${warning.code}:${warning.subject ?? ""}:${index}`}
                        >
                          <div className="diag-row">
                            <Badge tone={levelTone(warning.level)}>
                              {t(`level.${warning.level}`)}
                            </Badge>
                            <span className="mono diag-code">
                              {warning.code}
                            </span>
                            {warning.subject ? (
                              <span className="mono muted">
                                {warning.subject}
                              </span>
                            ) : null}
                            {ignored ? (
                              <Badge tone="muted">
                                {t("diag.warningIgnoredTag")}
                              </Badge>
                            ) : null}
                          </div>
                          <p>{warning.message}</p>
                          <div className="row-actions">
                            {warning.code === "no-providers" ? (
                              <button
                                type="button"
                                className="link-btn"
                                onClick={() =>
                                  void fixProviders(config.file.path)
                                }
                                disabled={fixing !== null}
                              >
                                {fixing === config.file.path
                                  ? t("misc.loading")
                                  : t("diag.ensureProviders")}
                              </button>
                            ) : null}
                            {ignored ? (
                              <button
                                type="button"
                                className="link-btn"
                                onClick={() =>
                                  void toggleWarningIgnore(
                                    config.file.path,
                                    warning,
                                    false,
                                  )
                                }
                                disabled={busy}
                              >
                                {busy ? t("misc.loading") : t("reqdiag.restore")}
                              </button>
                            ) : (
                              <button
                                type="button"
                                className="link-btn"
                                onClick={() =>
                                  void toggleWarningIgnore(
                                    config.file.path,
                                    warning,
                                    true,
                                  )
                                }
                                disabled={busy}
                                title={t("diag.ignoreWarningHint")}
                              >
                                {busy
                                  ? t("misc.loading")
                                  : t("diag.ignoreWarning")}
                              </button>
                            )}
                          </div>
                        </li>
                      );
                    })}
                  </ul>
                )}
              </>
            );
          })()}

          {config.providers.length > 0 ? (
            <>
              <h3 className="subhead">{t("diag.rawKeys")}</h3>
              <div className="key-list">
                {config.providers.map((provider) => (
                  <div className="key-row" key={provider.id}>
                    <span className="mono key-id">{provider.id}</span>
                    <Badge tone={provider.auth === "plain" ? "warn" : "muted"}>
                      {t(`auth.${provider.auth}`)}
                    </Badge>
                    <span className="keys">
                      {provider.rawKeys.map((key) => (
                        <span className="key-chip mono" key={key}>
                          {key}
                        </span>
                      ))}
                    </span>
                  </div>
                ))}
              </div>
            </>
          ) : null}
        </section>
      ))}
        </>
      ) : null}

      {conversion ? (
        <Modal
          wide
          title={t("diag.convertTitle")}
          subtitle={`${shortPath(conversion.path)} · ${conversion.currentFlavor.toUpperCase()} → ${conversion.targetFlavor.toUpperCase()}`}
          onClose={() => {
            if (!converting) setConversion(null);
          }}
          footer={
            <>
              <button
                type="button"
                className="btn"
                onClick={() => setConversion(null)}
                disabled={converting}
              >
                {t("diag.convertCancel")}
              </button>
              <button
                type="button"
                className="btn primary"
                onClick={() => void confirmConversion()}
                disabled={converting || !conversion.changed}
              >
                {converting ? t("misc.loading") : t("diag.convertApply")}
              </button>
            </>
          }
        >
          <div className="convert-meta">
            <Badge tone="accent">
              {conversion.providerCount} {t("diag.convertProviders")}
            </Badge>
            <Badge tone="muted">
              {conversion.modelCount} {t("diag.convertModels")}
            </Badge>
            <Badge tone="warn">{t("diag.convertBackup")}</Badge>
          </div>
          {conversion.warnings.length > 0 ? (
            <ul className="warn-list">
              {conversion.warnings.map((warning, index) => (
                <li key={index}>
                  <Badge tone="warn">{t("level.warn")}</Badge>
                  <span className="warn-text">{warning}</span>
                </li>
              ))}
            </ul>
          ) : null}
          <pre className="diff">
            {conversion.diff || t("diag.convertNoChange")}
          </pre>
        </Modal>
      ) : null}
    </div>
  );
}
