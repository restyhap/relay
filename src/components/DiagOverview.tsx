import { useMemo } from "react";
import { formatTime, shortPath } from "../format";
import { isWarningIgnored } from "../permanentIgnores";
import type {
  ConfigSummary,
  DiagSnapshot,
  PermanentIgnores,
} from "../types";
import { Badge, type Tone } from "./Badge";
import { KIND_META, openQuickFixIssues } from "./QuickFixes";

function scopeTone(scope: string) {
  return scope === "project" ? "ok" : scope === "env" ? "warn" : "accent";
}

/** Number badge shown on the overview tiles. */
function Value({
  value,
  tone,
}: {
  value: number;
  tone: Tone;
}) {
  return <span className={`diag-overview-value tone-${tone}`}>{value}</span>;
}

/**
 * 总览 tab of 配置诊断: the module's sections at a glance — open quick-fix
 * cards, runtime problems from the chain log, and per-config warnings — each
 * summary linking straight into its own tab. Counts come from the same snapshot
 * the tabs poll, so the overview never triggers extra requests.
 */
export function DiagOverview({
  configs,
  permanent,
  snapshot,
  onOpenTab,
  t,
}: {
  configs: ConfigSummary[];
  permanent: PermanentIgnores | null;
  snapshot: DiagSnapshot | null;
  onOpenTab: (tab: "fixes" | "requests" | "configs") => void;
  t: (k: string) => string;
}) {
  const openIssues = useMemo(
    () => openQuickFixIssues(snapshot, permanent).slice(0, 4),
    [snapshot, permanent],
  );

  const warningSummaries = useMemo(
    () =>
      configs.map((config) => {
        const visible = config.warnings.filter(
          (warning) =>
            !isWarningIgnored(permanent, config.file.path, warning),
        );
        const ignored = config.warnings.length - visible.length;
        return { config, visible, ignored };
      }),
    [configs, permanent],
  );

  const parseErrors = configs.filter((config) => config.parseError).length;
  const missingFiles = configs.filter((config) => !config.file.exists).length;
  const warningCount = warningSummaries.reduce(
    (sum, item) => sum + item.visible.length,
    0,
  );
  const ignoredWarningCount = warningSummaries.reduce(
    (sum, item) => sum + item.ignored,
    0,
  );

  const totals = snapshot?.summary.totals ?? null;
  const affected = totals?.affectedModels ?? 0;
  const chainFailures = totals?.chainFailures ?? 0;
  const openCount = openIssues.length;

  const providerIds = new Set<string>();
  const modelStates = new Map<string, boolean>();
  for (const config of configs) {
    for (const provider of config.providers) {
      providerIds.add(provider.id);
      for (const model of provider.models) {
        const key = `${provider.id}/${model.id}`;
        const previous = modelStates.get(key);
        modelStates.set(
          key,
          previous === undefined ? model.disabled : previous && model.disabled,
        );
      }
    }
  }
  const enabledModels = [...modelStates.values()].filter(
    (disabled) => !disabled,
  ).length;

  return (
    <div className="stack diag-overview">
      <p className="muted rules">{t("diag.overview.hint")}</p>

      <section className="panel">
        <div className="panel-head">
          <h2>{t("diag.overview.assets")}</h2>
          <button
            type="button"
            className="btn small"
            onClick={() => onOpenTab("configs")}
          >
            {t("diag.overview.goConfigs")}
          </button>
        </div>
        <div className="stats">
          <div className="stat">
            <span className="stat-value">{providerIds.size}</span>
            <span className="stat-label">{t("diag.overview.providers")}</span>
          </div>
          <div className="stat">
            <span className="stat-value">{enabledModels}</span>
            <span className="stat-label">{t("diag.overview.models")}</span>
          </div>
          <div className="stat">
            <span className="stat-value">{configs.length}</span>
            <span className="stat-label">{t("diag.overview.files")}</span>
          </div>
          <div className="stat">
            <span className="stat-value">{snapshot?.totalEvents ?? 0}</span>
            <span className="stat-label">{t("diag.overview.range")}</span>
          </div>
        </div>
        <p className="hint">
          {t("diag.overview.updated")}{" "}
          {snapshot?.summary.updated ? (
            <span className="mono">
              {formatTime(snapshot.summary.updated)}
            </span>
          ) : (
            t("diag.overview.noEvents")
          )}
          {missingFiles > 0
            ? ` · ${t("diag.overview.filesMissing").replace("{n}", String(missingFiles))}`
            : ""}
          {parseErrors > 0
            ? ` · ${t("diag.overview.parseErrors").replace("{n}", String(parseErrors))}`
            : ""}
        </p>
      </section>

      <div className="stats">
        <div className="stat">
          <Value value={openCount} tone={openCount > 0 ? "warn" : "ok"} />
          <span className="stat-label">{t("diag.overview.fixesOpen")}</span>
        </div>
        <div className="stat">
          <Value value={affected} tone={affected > 0 ? "danger" : "ok"} />
          <span className="stat-label">{t("reqdiag.stat.affected")}</span>
        </div>
        <div className="stat">
          <Value
            value={chainFailures}
            tone={chainFailures > 0 ? "danger" : "ok"}
          />
          <span className="stat-label">{t("reqdiag.stat.failures")}</span>
        </div>
        <div className="stat">
          <Value
            value={warningCount}
            tone={warningCount + parseErrors > 0 ? "warn" : "ok"}
          />
          <span className="stat-label">
            {t("diag.overview.warningCount")}
            {parseErrors > 0
              ? ` · ${t("diag.overview.parseErrors").replace(
                  "{n}",
                  String(parseErrors),
                )}`
              : ""}
          </span>
        </div>
      </div>

      <section className="panel">
        <div className="panel-head">
          <h2>{t("diag.overview.fixes")}</h2>
          <div className="row-actions">
            {openCount > 0 ? (
              <Badge tone="warn">
                {t("diag.overview.pending").replace("{n}", String(openCount))}
              </Badge>
            ) : (
              <Badge tone="ok">{t("diag.overview.allDone")}</Badge>
            )}
            <button
              type="button"
              className="btn small"
              onClick={() => onOpenTab("fixes")}
            >
              {t("diag.overview.goFixes")}
            </button>
          </div>
        </div>
        {openCount === 0 ? (
          <div className="ok-row">{t("diag.overview.noFixes")}</div>
        ) : (
          <ul className="diag-overview-list">
            {openIssues.map((issue) => {
              const meta = KIND_META[issue.kind as keyof typeof KIND_META];
              return (
                <li key={issue.key}>
                  <Badge tone={meta.tone}>{t(meta.title)}</Badge>
                  <span className="mono diag-overview-subject" title={issue.models.join("、")}>
                    {issue.kind === "key"
                      ? issue.provider
                      : issue.models.length === 1
                        ? issue.models[0]
                        : `${issue.models[0]} +${issue.models.length - 1}`}
                  </span>
                  <span className="muted">
                    {t("diag.overview.issueModels").replace(
                      "{n}",
                      String(issue.models.length),
                    )}
                  </span>
                  <span className="muted">
                    {t("fix.failures")} {issue.failures}
                  </span>
                  {issue.lastAt ? (
                    <span className="muted" title={new Date(issue.lastAt).toLocaleString()}>
                      {formatTime(issue.lastAt)}
                    </span>
                  ) : null}
                </li>
              );
            })}
          </ul>
        )}
      </section>

      <section className="panel">
        <div className="panel-head">
          <h2>{t("reqdiag.title")}</h2>
          <div className="row-actions">
            <Badge tone={affected > 0 ? "danger" : "ok"}>
              {t("reqdiag.stat.affected")} · {affected}
            </Badge>
            <button
              type="button"
              className="btn small"
              onClick={() => onOpenTab("requests")}
            >
              {t("diag.overview.goRequests")}
            </button>
          </div>
        </div>
        <div className="diag-overview-meta">
          <span>
            {t("reqdiag.stat.requests")} {totals?.requests ?? 0}
          </span>
          <span>
            {t("reqdiag.attempts")} {totals?.attempts ?? 0}
          </span>
          <span>
            {t("reqdiag.stat.failures")} {chainFailures}
          </span>
          <span>
            {t("reqdiag.stat.rateLimited")} {totals?.rateLimited ?? 0}
          </span>
          <span className="muted">
            {snapshot && snapshot.totalEvents > 0
              ? t("diag.overview.window").replace(
                  "{n}",
                  String(snapshot.totalEvents),
                )
              : t("diag.overview.noEvents")}
          </span>
          {snapshot?.summary.updated ? (
            <span
              className="muted"
              title={new Date(snapshot.summary.updated).toLocaleString()}
            >
              {t("diag.overview.updated")} {formatTime(snapshot.summary.updated)}
            </span>
          ) : null}
        </div>
      </section>

      <section className="panel">
        <div className="panel-head">
          <h2>{t("diag.overview.warnings")}</h2>
          <div className="row-actions">
            {ignoredWarningCount > 0 ? (
              <Badge tone="muted">
                {t("diag.overview.ignoreCount").replace(
                  "{n}",
                  String(ignoredWarningCount),
                )}
              </Badge>
            ) : null}
            <button
              type="button"
              className="btn small"
              onClick={() => onOpenTab("configs")}
            >
              {t("diag.overview.goConfigs")}
            </button>
          </div>
        </div>
        {warningCount === 0 && parseErrors === 0 ? (
          <div className="ok-row">{t("diag.overview.noWarnings")}</div>
        ) : (
          <ul className="diag-overview-files">
            {warningSummaries.map(({ config, visible, ignored }) => (
              <li key={`${config.file.scope}:${config.file.path}`}>
                <Badge tone={scopeTone(config.file.scope)}>
                  {t(`scope.${config.file.scope}`)}
                </Badge>
                <span className="mono" title={config.file.path}>
                  {shortPath(config.file.path)}
                </span>
                {config.parseError ? (
                  <Badge tone="danger">{t("diag.parseError")}</Badge>
                ) : (
                  <Badge tone={visible.length > 0 ? "warn" : "ok"}>
                    {t("diag.overview.warningCount")} {visible.length}
                    {ignored > 0 ? ` · ${ignored}` : ""}
                  </Badge>
                )}
                {!config.file.exists ? (
                  <Badge tone="warn">{t("file.missing")}</Badge>
                ) : null}
              </li>
            ))}
          </ul>
        )}
        {missingFiles > 0 ? (
          <p className="hint">
            {t("diag.overview.filesMissing").replace(
              "{n}",
              String(missingFiles),
            )}
          </p>
        ) : null}
      </section>
    </div>
  );
}
