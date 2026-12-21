import { useMemo, useState } from "react";
import type { DiagEvent, DiagModelRow, DiagSnapshot } from "../types";
import { formatTime } from "../format";
import { Badge, type Tone } from "./Badge";
import {
  DataTable,
  measureTextWidth,
  type DataTableColumn,
} from "./DataTable";

/** Badge tone for a diag reason: permanent errors are red, transient amber. */
function reasonTone(reason: string): Tone {
  switch (reason) {
    case "ok":
      return "ok";
    case "rate_limited":
    case "timeout":
    case "server":
    case "breaker":
      return "warn";
    case "unauthorized":
    case "forbidden":
    case "billing":
    case "not_found":
      return "danger";
    default:
      return "muted";
  }
}

/** Translate a reason key, falling back to 其他错误 for unknown values. */
function reasonLabel(reason: string, t: (k: string) => string): string {
  const key = `reqdiag.reason.${reason}`;
  const label = t(key);
  if (label !== key) return label;
  const fallback = t("reqdiag.reason.other");
  return fallback !== "reqdiag.reason.other" ? fallback : reason;
}

/** Fixed-width clock time for the event log (relative times would blur). */
function clock(ts: number): string {
  const date = new Date(ts);
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(
    date.getHours(),
  )}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

function latency(ms: number): string {
  if (ms < 1000) return `${ms}ms`;
  return `${(ms / 1000).toFixed(1)}s`;
}

/**
 * Runtime request diagnostics for the chain gateway: which provider/model
 * failed while relay/* chains were in use, how often, why and when.
 */
export function RequestDiag({
  snapshot,
  error,
  busy,
  onRefresh,
  onClear,
  onIgnore,
  onRestore,
  t,
}: {
  snapshot: DiagSnapshot | null;
  error: string | null;
  busy: boolean;
  onRefresh: () => void;
  onClear: () => void;
  onIgnore: (row: DiagModelRow) => void;
  onRestore: (row: DiagModelRow) => void;
  t: (k: string) => string;
}) {
  const [showAll, setShowAll] = useState(false);
  const [showIgnored, setShowIgnored] = useState(false);
  const [showResolved, setShowResolved] = useState(true);

  const summary = snapshot?.summary;
  const totals = summary?.totals;
  const hasLog = Boolean(snapshot && snapshot.totalEvents > 0);
  const activeModels = useMemo(
    () => (summary?.models ?? []).filter((row) => !row.resolved),
    [summary],
  );
  const ignoredModels = useMemo(
    () => (summary?.models ?? []).filter((row) => row.ignored && row.failures > 0),
    [summary],
  );
  /** Failures that no longer count because the model succeeded afterwards (or
   * was disabled / left every chain). Hidden by default, but a later success
   * must not make the failure history disappear entirely — opencode-go was
   * "missing" here for exactly that reason. */
  const recoveredModels = useMemo(
    () =>
      (summary?.models ?? []).filter(
        (row) => row.failures > 0 && row.resolved && !row.ignored,
      ),
    [summary],
  );
  const models = useMemo(() => {
    const rows = showIgnored
      ? [...ignoredModels, ...activeModels]
      : activeModels;
    return showResolved ? [...rows, ...recoveredModels] : rows;
  }, [activeModels, ignoredModels, recoveredModels, showIgnored, showResolved]);
  const visibleModels = useMemo(
    () => (showAll ? models : models.filter((row) => row.failures > 0)),
    [models, showAll],
  );
  const resolvedCount = recoveredModels.length;
  const ignoredCount = ignoredModels.length;
  const events = snapshot?.events ?? [];

  // Content-hug minimum for the model column: widest visible key, canvas
  // measured (WebKit-safe), capped so long ids truncate with a tooltip.
  const modelColPx = useMemo(() => {
    if (visibleModels.length === 0) return 200;
    let text = "";
    for (const row of visibleModels) {
      if (row.model.length > text.length) text = row.model;
    }
    return Math.max(
      150,
      Math.round(Math.min(measureTextWidth(text) + 30, 360)),
    );
  }, [visibleModels]);

  const eventModelColPx = useMemo(() => {
    if (events.length === 0) return 200;
    let text = "";
    for (const event of events) {
      if (event.model.length > text.length) text = event.model;
    }
    return Math.max(
      150,
      Math.round(Math.min(measureTextWidth(text) + 30, 320)),
    );
  }, [events]);

  const columns: DataTableColumn<DiagModelRow>[] = [
    {
      key: "model",
      header: t("reqdiag.col.model"),
      min: modelColPx,
      grow: 1.4,
      cellClassName: "model",
      render: (row) => (
        <span className="mono model-id" title={row.model}>
          {row.model}
          {row.ignored ? (
            <Badge tone="muted">{t("reqdiag.ignoredTag")}</Badge>
          ) : null}
          {!row.ignored && row.resolved && row.failures > 0 ? (
            <Badge tone="muted">{t("reqdiag.resolvedTag")}</Badge>
          ) : null}
        </span>
      ),
    },
    {
      key: "total",
      header: t("reqdiag.col.attempts"),
      min: 54,
      grow: 0.4,
      cellClassName: "num",
      render: (row) => row.total,
    },
    {
      key: "failures",
      header: t("reqdiag.col.failures"),
      min: 54,
      grow: 0.4,
      cellClassName: "num",
      render: (row) =>
        row.failures > 0 ? (
          <span className="reqdiag-bad">{row.failures}</span>
        ) : (
          row.failures
        ),
    },
    {
      key: "rateLimited",
      header: t("reqdiag.col.rateLimited"),
      min: 54,
      grow: 0.4,
      cellClassName: "num",
      render: (row) =>
        row.rateLimited > 0 ? (
          <span className="reqdiag-bad">{row.rateLimited}</span>
        ) : (
          row.rateLimited
        ),
    },
    {
      key: "errorRate",
      header: t("reqdiag.col.errorRate"),
      min: 64,
      grow: 0.4,
      cellClassName: "num",
      render: (row) => `${Math.round(row.errorRate * 100)}%`,
    },
    {
      key: "reason",
      header: t("reqdiag.col.reason"),
      min: 132,
      grow: 1,
      render: (row) =>
        row.lastReason ? (
          <Badge tone={reasonTone(row.lastReason)} title={row.lastDetail ?? undefined}>
            {reasonLabel(row.lastReason, t)}
          </Badge>
        ) : (
          <Badge tone="ok">{t("reqdiag.neverFailed")}</Badge>
        ),
    },
    {
      key: "lastAt",
      header: t("reqdiag.col.lastTime"),
      min: 96,
      grow: 0.6,
      render: (row) => {
        const ts = row.lastErrorAt ?? row.lastOkAt;
        if (ts == null) return "—";
        return (
          <span title={new Date(ts).toLocaleString()}>{formatTime(ts)}</span>
        );
      },
    },
    {
      key: "action",
      header: t("reqdiag.col.action"),
      min: 72,
      grow: 0.3,
      render: (row) =>
        row.ignored ? (
          <button
            type="button"
            className="btn small"
            onClick={() => onRestore(row)}
            disabled={busy}
            title={t("reqdiag.restoreHint")}
          >
            {t("reqdiag.restore")}
          </button>
        ) : (
          <button
            type="button"
            className="btn small"
            onClick={() => onIgnore(row)}
            disabled={busy}
            title={t("reqdiag.ignoreHint")}
          >
            {t("reqdiag.ignore")}
          </button>
        ),
    },
  ];

  const eventColumns: DataTableColumn<DiagEvent>[] = [
    {
      key: "time",
      header: t("reqdiag.col.time"),
      min: 100,
      grow: 0.8,
      render: (event) => (
        <span className="mono" title={new Date(event.ts).toLocaleString()}>
          {clock(event.ts)}
        </span>
      ),
    },
    {
      key: "chain",
      header: t("reqdiag.col.chain"),
      min: 76,
      grow: 0.5,
      render: (event) => <span className="mono">{event.chain}</span>,
    },
    {
      key: "model",
      header: t("reqdiag.col.model"),
      min: eventModelColPx,
      grow: 1.3,
      cellClassName: "model",
      render: (event) => (
        <span className="mono model-id" title={event.detail ?? event.model}>
          {event.model}
        </span>
      ),
    },
    {
      key: "result",
      header: t("reqdiag.col.result"),
      min: 64,
      grow: 0.5,
      cellClassName: "status",
      render: (event) =>
        event.ok ? (
          <Badge tone="ok">{t("reqdiag.result.ok")}</Badge>
        ) : (
          <Badge tone="danger">{t("reqdiag.result.fail")}</Badge>
        ),
    },
    {
      key: "reason",
      header: t("reqdiag.col.reason"),
      min: 150,
      grow: 0.9,
      render: (event) => (
        <span className="reqdiag-reason" title={event.detail ?? undefined}>
          <Badge tone={reasonTone(event.reason)}>
            {reasonLabel(event.reason, t)}
          </Badge>
          {event.http != null ? (
            <span className="mono muted">HTTP {event.http}</span>
          ) : null}
        </span>
      ),
    },
    {
      key: "latency",
      header: t("reqdiag.col.latency"),
      min: 64,
      grow: 0.5,
      cellClassName: "num",
      render: (event) => latency(event.latencyMs),
    },
  ];

  return (
    <section className="panel">
      <div className="panel-head">
        <h2>{t("reqdiag.title")}</h2>
        <div className="row-actions">
          <Badge
            tone={
              totals && totals.affectedModels > 0 ? "danger" : "ok"
            }
          >
            {t("reqdiag.stat.affected")} · {totals?.affectedModels ?? 0}
          </Badge>
          <button
            type="button"
            className="btn small"
            onClick={onRefresh}
            disabled={busy}
          >
            {t("reqdiag.refresh")}
          </button>
          <button
            type="button"
            className="btn small"
            onClick={onClear}
            disabled={busy || !hasLog}
          >
            {busy ? t("misc.loading") : t("reqdiag.clear")}
          </button>
        </div>
      </div>
      <p className="muted rules">{t("reqdiag.hint")}</p>

      <div className="stats reqdiag-stats">
        <div className="stat">
          <span className="stat-value">{totals?.requests ?? 0}</span>
          <span className="stat-label" title={t("reqdiag.totalsHint")}>
            {t("reqdiag.stat.requests")}
          </span>
        </div>
        <div className="stat">
          <span className="stat-value">{totals?.chainFailures ?? 0}</span>
          <span className="stat-label" title={t("reqdiag.totalsHint")}>
            {t("reqdiag.stat.failures")}
          </span>
        </div>
        <div className="stat">
          <span className="stat-value">{totals?.rateLimited ?? 0}</span>
          <span className="stat-label">{t("reqdiag.stat.rateLimited")}</span>
        </div>
        <div className="stat">
          <span className="stat-value">{totals?.affectedModels ?? 0}</span>
          <span className="stat-label">{t("reqdiag.stat.affected")}</span>
        </div>
      </div>

      {error ? <div className="inline-error">{error}</div> : null}

      {hasLog ? (
        <>
          <div className="reqdiag-block">
            <div className="schema-head reqdiag-head">
              <h3 className="subhead">{t("reqdiag.summary")}</h3>
              <div className="row-actions">
                {resolvedCount > 0 ? (
                  <button
                    type="button"
                    className="btn small"
                    onClick={() => setShowResolved((value) => !value)}
                    title={t("reqdiag.resolvedHint")}
                  >
                    {showResolved
                      ? t("reqdiag.hideResolved")
                      : t("reqdiag.showResolved").replace(
                          "{n}",
                          String(resolvedCount),
                        )}
                  </button>
                ) : null}
                {ignoredCount > 0 ? (
                  <button
                    type="button"
                    className="btn small"
                    onClick={() => setShowIgnored((value) => !value)}
                  >
                    {showIgnored
                      ? t("reqdiag.hideIgnored")
                      : t("reqdiag.showIgnored").replace(
                          "{n}",
                          String(ignoredCount),
                        )}
                  </button>
                ) : null}
                <label className="switch">
                  <input
                    type="checkbox"
                    checked={showAll}
                    onChange={(event) => setShowAll(event.target.checked)}
                  />
                  <span>{t("reqdiag.showAll")}</span>
                </label>
              </div>
            </div>
            {visibleModels.length > 0 ? (
              <DataTable<DiagModelRow>
                columns={columns}
                rows={visibleModels}
                rowKeyOf={(row) => row.model}
                label={t("reqdiag.summary")}
              />
            ) : (
              <div className="ok-row">{t("reqdiag.noProblems")}</div>
            )}
          </div>

          <div className="reqdiag-block">
            <div className="schema-head reqdiag-head">
              <h3 className="subhead">{t("reqdiag.recent")}</h3>
              <span className="muted reqdiag-count">
                {snapshot?.totalEvents ?? 0} / {summary?.maxEvents ?? 0}{" "}
                {t("reqdiag.eventsCount")}
              </span>
            </div>
            <DataTable<DiagEvent>
              columns={eventColumns}
              rows={events}
              rowKeyOf={(event) =>
                `${event.ts}-${event.chain}-${event.model}-${event.phase}-${event.reason}-${event.latencyMs}`
              }
              label={t("reqdiag.recent")}
              maxHeight={320}
            />
          </div>
        </>
      ) : (
        <div className="reqdiag-empty">{t("reqdiag.empty")}</div>
      )}
    </section>
  );
}
