import { useEffect, useMemo, useRef, useState } from "react";
import {
  disableModel,
  ignorePermanentIssues,
  ignoreRequestDiag,
  probeProvider,
  removeModelsFromChains,
  restorePermanentIssues,
  saveProviderSecret,
  setModelSelection,
} from "../api";
import { copyText } from "../clipboard";
import { formatTime } from "../format";
import { broadcastPermanentIgnores, isIssueIgnored } from "../permanentIgnores";
import { probeFailure } from "../probeFailure";
import { withTimeout } from "../withTimeout";
import type {
  ConfigSummary,
  DiagModelRow,
  DiagSnapshot,
  PermanentIgnores,
} from "../types";
import { Badge, type Tone } from "./Badge";
import { useToast, useToastMessage } from "./Toast";

export type QuickKind =
  | "key"
  | "billing"
  | "forbidden"
  | "missing"
  | "limited"
  | "upstream"
  | "info"
  | "unknown";

export interface QuickIssue {
  key: string;
  kind: QuickKind;
  provider: string;
  rows: DiagModelRow[];
  models: string[];
  failures: number;
  rateLimited: number;
  lastAt: number | null;
  detail: string | null;
}

export const KIND_META: Record<
  QuickKind,
  { tone: Tone; title: string; body: string }
> = {
  key: { tone: "danger", title: "fix.keyTitle", body: "fix.keyBody" },
  billing: {
    tone: "warn",
    title: "fix.billingTitle",
    body: "fix.billingBody",
  },
  forbidden: {
    tone: "danger",
    title: "fix.forbiddenTitle",
    body: "fix.forbiddenBody",
  },
  missing: { tone: "danger", title: "fix.missingTitle", body: "fix.missingBody" },
  limited: { tone: "warn", title: "fix.limitedTitle", body: "fix.limitedBody" },
  upstream: {
    tone: "warn",
    title: "fix.upstreamTitle",
    body: "fix.upstreamBody",
  },
  info: { tone: "muted", title: "fix.infoTitle", body: "fix.infoBody" },
  unknown: { tone: "muted", title: "fix.unknownTitle", body: "fix.unknownBody" },
};

const KIND_ORDER: Record<QuickKind, number> = {
  key: 0,
  billing: 1,
  forbidden: 2,
  missing: 3,
  upstream: 4,
  limited: 5,
  info: 6,
  unknown: 7,
};

function message(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

/** Map the newest runtime failure reason to the same quick-fix kind that the
 * backend `request_diag::issue_kind` returns. */
const LATEST_REASON_KIND: Record<string, QuickKind> = {
  unauthorized: "key",
  billing: "billing",
  forbidden: "forbidden",
  not_found: "missing",
  rate_limited: "limited",
  server: "upstream",
  timeout: "upstream",
  network: "upstream",
  breaker: "info",
};

/** One problem kind per row, newest failure first; counts are only a fallback
 * for older snapshots without `lastReason`. Mirrors `request_diag::issue_kind`
 * so permanent ignores agree on both sides. */
export function rowKind(row: DiagModelRow): QuickKind {
  const latest = row.lastReason ? LATEST_REASON_KIND[row.lastReason] : undefined;
  if (latest) return latest;
  if (row.unauthorized > 0) return "key";
  if (row.billing > 0) return "billing";
  if (row.forbidden > 0) return "forbidden";
  if (row.notFound > 0) return "missing";
  if (row.rateLimited > 0) return "limited";
  if (row.server + row.timeout + row.network > 0) return "upstream";
  if (row.breaker > 0) return "info";
  return "unknown";
}

/** Only models with failures are candidates; each model lands in exactly one
 * issue, most permanent cause first. Permanently ignored `(provider, kind)`
 * pairs are skipped so a new model cannot revive a dismissed issue. */
export function deriveIssues(
  snapshot: DiagSnapshot | null,
  permanent: PermanentIgnores | null,
): QuickIssue[] {
  const rows = (snapshot?.summary.models ?? []).filter(
    (row) =>
      row.failures > 0 &&
      !row.ignored &&
      !isIssueIgnored(permanent, row.provider, rowKind(row)),
  );
  const issues: QuickIssue[] = [];

  const keyRows = new Map<string, DiagModelRow[]>();
  for (const row of rows) {
    if (row.unauthorized === 0) continue;
    const list = keyRows.get(row.provider) ?? [];
    list.push(row);
    keyRows.set(row.provider, list);
  }
  for (const [provider, list] of keyRows) {
    issues.push({
      key: `key:${provider}`,
      kind: "key",
      provider,
      rows: list,
      models: list.map((row) => row.model),
      failures: list.reduce((sum, row) => sum + row.failures, 0),
      rateLimited: list.reduce((sum, row) => sum + row.rateLimited, 0),
      lastAt: Math.max(...list.map((row) => row.lastErrorAt ?? 0)) || null,
      detail: list.find((row) => row.lastDetail)?.lastDetail ?? null,
    });
  }
  const grouped = new Set(
    [...keyRows.values()].flat().map((row) => row.model),
  );

  for (const row of rows) {
    if (grouped.has(row.model)) continue;
    const kind = rowKind(row);
    issues.push({
      key: `${kind}:${row.model}`,
      kind,
      provider: row.provider,
      rows: [row],
      models: [row.model],
      failures: row.failures,
      rateLimited: row.rateLimited,
      lastAt: row.lastErrorAt ?? row.lastOkAt,
      detail: row.lastDetail,
    });
  }

  issues.sort(
    (a, b) =>
      KIND_ORDER[a.kind] - KIND_ORDER[b.kind] || b.failures - a.failures,
  );
  return issues;
}

/** Issues that still need a decision — the count the overview tab and the
 * quick-fix tab badge show (cards already handled by the backend resolution
 * are not open even though their history is still in the log). */
export function openQuickFixIssues(
  snapshot: DiagSnapshot | null,
  permanent: PermanentIgnores | null,
): QuickIssue[] {
  return deriveIssues(snapshot, permanent).filter(
    (issue) => !issue.rows.every((row) => row.resolved),
  );
}

/**
 * Quick fixes for known runtime problems: the deterministic ones apply the data
 * change directly (re-key, disable, remove from chains); the rest are listed
 * with their detail so the user understands what happened.
 */
export function QuickFixes({
  configs,
  snapshot,
  permanent,
  onPermanentChange,
  t,
  onApplied,
  onRefresh,
}: {
  configs: ConfigSummary[];
  snapshot: DiagSnapshot | null;
  permanent: PermanentIgnores | null;
  onPermanentChange: (next: PermanentIgnores) => void;
  t: (k: string) => string;
  onApplied: () => void;
  onRefresh: () => Promise<void> | void;
}) {
  const toast = useToast();
  const allIssues = useMemo(
    () => deriveIssues(snapshot, permanent),
    [snapshot, permanent],
  );
  const [showPermanent, setShowPermanent] = useState(false);
  const [processed, setProcessed] = useState<Set<string>>(new Set());
  const [leaving, setLeaving] = useState<Set<string>>(new Set());
  const [gone, setGone] = useState<Set<string>>(new Set());
  const cardNodes = useRef(new Map<string, HTMLElement>());
  const issueResolved = (issue: QuickIssue) =>
    issue.rows.every((row) => row.resolved);
  const issues = allIssues.filter(
    (issue) =>
      (!issueResolved(issue) || processed.has(issue.key)) &&
      !gone.has(issue.key),
  );
  const pending = allIssues.filter(
    (issue) =>
      !issueResolved(issue) &&
      !processed.has(issue.key) &&
      !leaving.has(issue.key) &&
      !gone.has(issue.key),
  ).length;

  useEffect(() => {
    if (gone.size === 0) return;
    setGone((current) => {
      const next = new Set(
        [...current].filter((key) =>
          allIssues.some((issue) => issue.key === key),
        ),
      );
      return next.size === current.size ? current : next;
    });
  }, [allIssues, gone.size]);

  /** Collapse a card (height/opacity) and drop it from the list. The caller
   * refreshes diagnostics afterwards so the removal is never abrupt. */
  function dismiss(issueKey: string, delay = 0) {
    return new Promise<void>((resolve) => {
      window.setTimeout(() => {
        const el = cardNodes.current.get(issueKey);
        setLeaving((current) => new Set(current).add(issueKey));
        if (el) {
          el.style.height = `${el.offsetHeight}px`;
          el.style.overflow = "hidden";
          requestAnimationFrame(() => {
            el.style.height = "0px";
            el.style.opacity = "0";
            el.style.transform = "translateY(-6px)";
            el.style.paddingTop = "0px";
            el.style.paddingBottom = "0px";
            el.style.borderWidth = "0px";
          });
        }
        window.setTimeout(() => {
          setGone((current) => new Set(current).add(issueKey));
          setLeaving((current) => {
            if (!current.has(issueKey)) return current;
            const next = new Set(current);
            next.delete(issueKey);
            return next;
          });
          cardNodes.current.delete(issueKey);
          resolve();
        }, 300);
      }, delay);
    });
  }
  const [busy, setBusy] = useState<string | null>(null);
  const [keyEditor, setKeyEditor] = useState<string | null>(null);
  const [keyDraft, setKeyDraft] = useState("");
  const setKeyError = useToastMessage("danger");
  const [keyPhase, setKeyPhase] = useState<"saving" | "testing" | null>(null);
  const [reenable, setReenable] = useState<string | null>(null);

  function configFor(provider: string): ConfigSummary | null {
    const candidates = configs.filter(
      (config) =>
        config.file.exists &&
        config.providers.some((item) => item.id === provider),
    );
    return (
      candidates.find((config) => config.file.scope === "global") ??
      candidates[0] ??
      null
    );
  }

  function providerModels(provider: string) {
    return (
      configFor(provider)?.providers.find((item) => item.id === provider)
        ?.models ?? []
    );
  }

  /** Step refs to strip from every chain for this issue: the failing models
   * themselves, or — when the provider's key is bad — every model of that
   * provider, since none of them can authenticate. Backend saves once and
   * refreshes the gateway, so routing changes at once. */
  function stepsToRemove(issue: QuickIssue): string[] {
    if (issue.kind !== "key") return issue.models;
    return providerModels(issue.provider).map(
      (model) => `${issue.provider}/${model.id}`,
    );
  }

  async function quarantine(issue: QuickIssue) {
    const config = configFor(issue.provider);
    setBusy(issue.key);
    try {
      let disabled = 0;
      if (config) {
        if (issue.kind === "key") {
          for (const model of providerModels(issue.provider)) {
            if (model.disabled) continue;
            await disableModel(config.file.path, issue.provider, model.id);
            disabled += 1;
          }
        } else {
          for (const row of issue.rows) {
            await disableModel(config.file.path, issue.provider, row.modelId);
            disabled += 1;
          }
        }
      }
      const chains = await removeModelsFromChains(stepsToRemove(issue));
      toast(
        "ok",
        `${t("fix.quarantineDone")} · ${t("fix.disabled")} ${disabled}` +
          (chains.length ? ` · ${chains.join("、")}` : ""),
      );
      setProcessed((current) => new Set(current).add(issue.key));
      onApplied();
      await dismiss(issue.key, 500);
      await onRefresh();
    } catch (err) {
      toast("danger", `${t("fix.applyFailed")} · ${message(err)}`);
    } finally {
      setBusy(null);
    }
  }

  /** 从链路移出：routing stops using the failing model, which is what actually
   * silences the chain errors — the model itself stays enabled and can be
   * added back on the chains page once the provider recovers. */
  async function removeFromChains(issue: QuickIssue) {
    const targets = stepsToRemove(issue);
    if (targets.length === 0) {
      toast("ok", t("fix.nothingToDo"));
      return;
    }
    setBusy(issue.key);
    try {
      const chains = await removeModelsFromChains(targets);
      toast(
        "ok",
        chains.length
          ? `${t("fix.removeDone")} · ${chains.join("、")}`
          : t("fix.nothingToDo"),
      );
      setProcessed((current) => new Set(current).add(issue.key));
      onApplied();
      await dismiss(issue.key, 500);
      await onRefresh();
    } catch (err) {
      toast("danger", `${t("fix.applyFailed")} · ${message(err)}`);
    } finally {
      setBusy(null);
    }
  }

  async function saveKey(issue: QuickIssue) {
    const secret = keyDraft.trim();
    if (!secret) {
      setKeyError(t("fix.keyRequired"));
      return;
    }
    const config = configFor(issue.provider);
    if (!config) {
      setKeyError(t("fix.providerGone"));
      return;
    }
    setBusy(issue.key);
    setKeyError(null);
    setKeyPhase("saving");
    try {
      await saveProviderSecret(issue.provider, secret);
      setKeyPhase("testing");
      const models = providerModels(issue.provider);
      const testModel =
        models.find((model) => !model.disabled)?.id ?? models[0]?.id;
      const probe = await withTimeout(
        probeProvider(config.file.path, issue.provider, "chat", testModel),
        30_000,
        t("fix.testTimeout"),
      );
      if (probe.ok) {
        toast("ok", t("fix.keySaved"));
        setKeyEditor(null);
        setKeyDraft("");
        setReenable(issue.provider);
        setProcessed((current) => new Set(current).add(issue.key));
        onApplied();
        await dismiss(issue.key, 700);
        await onRefresh();
      } else {
        setKeyError(probeFailure(probe, t));
      }
    } catch (err) {
      setKeyError(message(err));
    } finally {
      setKeyPhase(null);
      setBusy(null);
    }
  }

  async function enableAll(provider: string) {
    const config = configFor(provider);
    const models = providerModels(provider);
    if (!config || models.length === 0) return;
    setBusy(`key:${provider}`);
    try {
      await setModelSelection(
        config.file.path,
        provider,
        models.map((model) => model.id),
      );
      setReenable(null);
      toast("ok", t("fix.enabledAll"));
      onApplied();
      await onRefresh();
    } catch (err) {
      toast("danger", `${t("fix.applyFailed")} · ${message(err)}`);
    } finally {
      setBusy(null);
    }
  }

  /** Dismiss an issue without touching the config: it stays out of the totals,
   * the sidebar badge and this panel until restored from the request table. */
  async function ignoreIssue(issue: QuickIssue) {
    setBusy(issue.key);
    try {
      await ignoreRequestDiag(issue.models);
      toast(
        "ok",
        t("fix.ignoredDone").replace("{n}", String(issue.models.length)),
      );
      await dismiss(issue.key, 120);
      await onRefresh();
    } catch (err) {
      toast("danger", `${t("fix.ignoreFailed")} · ${message(err)}`);
    } finally {
      setBusy(null);
    }
  }

  /** Permanent decision: silence this provider + issue kind even for models
   * that fail the same way later. Restorable from the list at the bottom. */
  async function ignoreIssueForever(issue: QuickIssue) {
    setBusy(issue.key);
    try {
      const next = await ignorePermanentIssues([
        { provider: issue.provider, kind: issue.kind },
      ]);
      onPermanentChange(next);
      broadcastPermanentIgnores(next);
      toast("ok", t("fix.ignoredForeverDone"));
      await dismiss(issue.key, 120);
      await onRefresh();
    } catch (err) {
      toast("danger", `${t("fix.ignoreForeverFailed")} · ${message(err)}`);
    } finally {
      setBusy(null);
    }
  }

  async function restoreIssueForever(provider: string, kind: string) {
    setBusy(`forever:${provider}:${kind}`);
    try {
      const next = await restorePermanentIssues([{ provider, kind }]);
      onPermanentChange(next);
      broadcastPermanentIgnores(next);
      toast("ok", t("fix.restoredForeverDone"));
      await onRefresh();
    } catch (err) {
      toast("danger", `${t("fix.ignoreForeverFailed")} · ${message(err)}`);
    } finally {
      setBusy(null);
    }
  }

  async function copyDiagnostics(issue: QuickIssue) {
    const text = [
      `provider: ${issue.provider}`,
      `models: ${issue.models.join(", ")}`,
      `kind: ${issue.kind}`,
      `failures: ${issue.failures}`,
      `last_reason: ${issue.rows.map((row) => row.lastReason).join(", ")}`,
      `detail: ${issue.detail ?? ""}`,
    ].join("\n");
    const ok = await copyText(text);
    toast(ok ? "ok" : "danger", t(ok ? "fix.copied" : "fix.copyFailed"));
  }

  function openKey(issue: QuickIssue) {
    setKeyError(null);
    setKeyDraft("");
    setKeyEditor(issue.provider);
  }

  return (
    <section className="panel">
      <div className="panel-head">
        <h2>{t("fix.title")}</h2>
        {issues.length > 0 ? (
          <Badge tone={pending > 0 ? "warn" : "ok"}>
            {pending > 0 ? `${t("fix.open")} · ${pending}` : t("fix.done")}
          </Badge>
        ) : (
          <Badge tone="ok">{t("fix.empty")}</Badge>
        )}
      </div>
      <p className="muted rules">{t("fix.hint")}</p>

      {issues.length === 0 ? (
        leaving.size > 0 ? null : (
          <div className="ok-row fix-empty">{t("fix.empty")}</div>
        )
      ) : (
        <div className="fix-grid">
          {issues.map((issue) => {
            const meta = KIND_META[issue.kind];
            const providerExists = Boolean(configFor(issue.provider));
            const done = processed.has(issue.key) || issueResolved(issue);
            const editing =
              !done && keyEditor === issue.provider && providerExists;
            return (
              <article
                className={`fix-card fix-${issue.kind}${
                  leaving.has(issue.key) ? " fix-leaving" : ""
                }`}
                key={issue.key}
                ref={(el) => {
                  if (el) cardNodes.current.set(issue.key, el);
                }}
              >
                <div className="fix-head">
                  <Badge tone={meta.tone}>{t(meta.title)}</Badge>
                  {done ? <Badge tone="ok">{t("fix.processed")}</Badge> : null}
                  <span className="mono fix-subject" title={issue.models.join("、")}>
                    {issue.kind === "key"
                      ? issue.provider
                      : issue.models.length === 1
                        ? issue.models[0]
                        : `${issue.models[0]} +${issue.models.length - 1}`}
                  </span>
                </div>
                <p className="fix-body">{t(meta.body)}</p>
                <div className="fix-meta">
                  <span>
                    {t("fix.failures")} {issue.failures}
                  </span>
                  {issue.lastAt ? (
                    <span title={new Date(issue.lastAt).toLocaleString()}>
                      {t("fix.lastAt")} {formatTime(issue.lastAt)}
                    </span>
                  ) : null}
                </div>
                {issue.detail ? (
                  <p className="fix-detail mono" title={issue.detail}>
                    {issue.detail}
                  </p>
                ) : null}

                {issue.kind === "key" && !providerExists ? (
                  <p className="hint">{t("fix.providerGone")}</p>
                ) : null}

                {editing ? (
                  <div className="fix-key">
                    <input
                      type="password"
                      value={keyDraft}
                      onChange={(event) => setKeyDraft(event.target.value)}
                      placeholder={t("fix.keyPlaceholder")}
                      spellCheck={false}
                      autoFocus
                    />
                    <button
                      type="button"
                      className="btn small primary"
                      onClick={() => void saveKey(issue)}
                      disabled={busy !== null || !keyDraft.trim()}
                    >
                      {busy === issue.key ? t("misc.loading") : t("fix.saveTest")}
                    </button>
                    <button
                      type="button"
                      className="btn small"
                      onClick={() => {
                        setKeyEditor(null);
                        setKeyDraft("");
                        setKeyError(null);
                      }}
                      disabled={busy !== null}
                    >
                      {t("action.cancel")}
                    </button>
                  </div>
                ) : null}
                {editing && keyPhase ? (
                  <p className="hint fix-progress">
                    {keyPhase === "saving" ? t("fix.saving") : t("fix.testing")}
                  </p>
                ) : null}
                {editing ? <p className="hint">{t("fix.keyHint")}</p> : null}

                {reenable === issue.provider ? (
                  <div className="fix-actions">
                    <button
                      type="button"
                      className="btn small primary"
                      onClick={() => void enableAll(issue.provider)}
                      disabled={busy !== null}
                    >
                      {t("fix.enableAll")}
                    </button>
                  </div>
                ) : null}

                <div className="fix-actions">
                  <button
                    type="button"
                    className="btn small"
                    onClick={() => void removeFromChains(issue)}
                    disabled={busy !== null || done}
                    title={t("fix.removeHint")}
                  >
                    {busy === issue.key ? t("fix.removing") : t("fix.remove")}
                  </button>
                  <button
                    type="button"
                    className="btn small"
                    onClick={() => void ignoreIssue(issue)}
                    disabled={busy !== null || done}
                    title={t("fix.ignoreHint")}
                  >
                    {busy === issue.key ? t("fix.ignoring") : t("fix.ignore")}
                  </button>
                  <button
                    type="button"
                    className="btn small"
                    onClick={() => void ignoreIssueForever(issue)}
                    disabled={busy !== null || done}
                    title={t("fix.ignoreForeverHint")}
                  >
                    {busy === issue.key
                      ? t("fix.ignoring")
                      : t("fix.ignoreForever")}
                  </button>
                  {issue.kind === "key" && !editing && providerExists && !done ? (
                    <button
                      type="button"
                      className="btn small primary"
                      onClick={() => openKey(issue)}
                      disabled={busy !== null}
                    >
                      {t("fix.rekey")}
                    </button>
                  ) : null}
                  {issue.kind === "key" && providerExists ? (
                    <button
                      type="button"
                      className="btn small"
                      onClick={() => void quarantine(issue)}
                      disabled={busy !== null || done}
                    >
                      {done ? t("fix.processed") : t("fix.disableProvider")}
                    </button>
                  ) : null}
                  {issue.kind === "missing" ? (
                    <button
                      type="button"
                      className="btn small"
                      onClick={() => void quarantine(issue)}
                      disabled={busy !== null || done}
                    >
                      {done ? t("fix.disabledLabel") : t("fix.disableModel")}
                    </button>
                  ) : null}
                  {issue.kind === "billing" ||
                  issue.kind === "unknown" ? (
                    <button
                      type="button"
                      className="btn small"
                      onClick={() => void copyDiagnostics(issue)}
                      disabled={busy !== null}
                    >
                      {t("fix.copy")}
                    </button>
                  ) : null}
                </div>
              </article>
            );
          })}
        </div>
      )}

      {permanent && permanent.issues.length > 0 ? (
        <div className="permanent-ignores">
          <button
            type="button"
            className="link-btn"
            onClick={() => setShowPermanent((value) => !value)}
          >
            {showPermanent
              ? t("fix.hideForeverIgnored")
              : t("fix.showForeverIgnored").replace(
                  "{n}",
                  String(permanent.issues.length),
                )}
          </button>
          {showPermanent ? (
            <div className="permanent-ignore-list">
              {permanent.issues.map((entry) => {
                const busyKey = `forever:${entry.provider}:${entry.kind}`;
                return (
                  <span
                    className="permanent-ignore"
                    key={`${entry.provider}:${entry.kind}`}
                  >
                    <span className="mono">
                      {entry.provider} ·{" "}
                      {t(
                        KIND_META[entry.kind as QuickKind]?.title ??
                          "fix.unknownTitle",
                      )}
                    </span>
                    <button
                      type="button"
                      className="link-btn"
                      onClick={() =>
                        void restoreIssueForever(entry.provider, entry.kind)
                      }
                      disabled={busy !== null}
                    >
                      {busy === busyKey
                        ? t("misc.loading")
                        : t("reqdiag.restore")}
                    </button>
                  </span>
                );
              })}
            </div>
          ) : null}
        </div>
      ) : null}
    </section>
  );
}
