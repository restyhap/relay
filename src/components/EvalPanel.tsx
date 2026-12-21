import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  abortEval,
  confirmAction,
  deleteEvalRun,
  getEvalBank,
  importEvalBank,
  isTauri,
  listEvalRuns,
  pickConfigFile,
  runEval,
} from "../api";
import type {
  ConfigSummary,
  EvalBankView,
  EvalCaseVerdict,
  EvalProgress,
  EvalReport,
  EvalRun,
} from "../types";
import { Badge } from "./Badge";
import { DataTable, type DataTableColumn } from "./DataTable";
import { Modal } from "./Modal";
import { useToast } from "./Toast";

type EvalTab = "run" | "history" | "bank";

const CORE_CATEGORIES = ["C5", "C6", "C7", "C9"];

/** 0..100 number or a dash — a missing score is never rendered as 0. */
export function showScore(value: number | null | undefined): string {
  return value === null || value === undefined ? "—" : value.toFixed(1);
}

/** Per-case score (0..1) as a 0..100 string; unjudged cases show a dash.
 * The status column already says 待复核/不支持, so a "0.0" next to it would
 * read as "answered wrong" when the case was never graded. */
export function showCaseScore(value: number | null | undefined): string {
  return value === null || value === undefined ? "—" : (value * 100).toFixed(1);
}

/** Compact date for "traceable to when" columns. */
export function showDate(secs: number | null | undefined): string {
  if (!secs) return "—";
  const date = new Date(secs * 1000);
  if (Number.isNaN(date.getTime())) return "—";
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(
    date.getHours(),
  )}:${pad(date.getMinutes())}`;
}

const STATUS_ZH: Record<string, string> = {
  scored: "已判分",
  needs_review: "待复核",
  na: "不支持",
  error: "错误",
};

export function statusLabel(key: string): string {
  return STATUS_ZH[key] ?? key;
}

export function statusTone(key: string): "ok" | "warn" | "muted" | "danger" {
  if (key === "scored") return "ok";
  if (key === "needs_review") return "warn";
  if (key === "error") return "danger";
  return "muted";
}

export function tierTone(tier: string): "ok" | "warn" | "danger" {
  if (tier === "A") return "ok";
  if (tier === "B") return "warn";
  return "danger";
}

/**
 * 任务评测页要读取的配置。
 *
 * `scan_configs` 的顺序是「环境变量 → 项目（就近优先）→ 全局」。从 OpenChamber
 * 启动桌面应用时，环境里有 `OPENCODE_CONFIG=~/.config/openchamber/opencode.managed.json`，
 * 这份托管配置只写了 plugins、没有任何 providers；旧写法
 * `configs.find((c) => c.file.exists)` 取第一份存在的配置，于是厂商下拉永远是空的。
 *
 * 规则：先找「真正定义了厂商」的配置（全局优先），都没有时才退回存在的全局/第一份
 * 配置，避免把「文件存在」当成「能评测」。
 */
export function evalTargetConfig(configs: ConfigSummary[]): ConfigSummary | null {
  const existing = configs.filter((config) => config.file.exists);
  const withProviders = existing.filter((config) => config.providers.length > 0);
  return (
    withProviders.find((config) => config.file.scope === "global") ??
    withProviders[0] ??
    existing.find((config) => config.file.scope === "global") ??
    existing[0] ??
    null
  );
}

/** One panel = the whole new scoring module: run, history, bank. The old
 * leaderboard weights and keyword "tests" are gone; every score shown here
 * comes from a stored run with its own trace (model, scope, judge, date). */
export function EvalPanel({
  configs,
  t,
}: {
  configs: ConfigSummary[];
  t: (k: string) => string;
}) {
  const [tab, setTab] = useState<EvalTab>("run");
  const [bankView, setBankView] = useState<EvalBankView | null>(null);
  const [runs, setRuns] = useState<EvalRun[]>([]);
  const [deletingId, setDeletingId] = useState<string | null>(null);
  const toast = useToast();

  // run form
  const [providerId, setProviderId] = useState<string>("");
  const [modelId, setModelId] = useState<string>("");
  const [profile, setProfile] = useState<"smoke" | "full">("smoke");
  const [categoryPick, setCategoryPick] = useState<string[]>([]);
  const [judgeProvider, setJudgeProvider] = useState<string>("");
  const [judgeModel, setJudgeModel] = useState<string>("");
  const [running, setRunning] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [progress, setProgress] = useState<EvalProgress[]>([]);
  const [runResult, setRunResult] = useState<EvalRun | null>(null);
  const [runDetail, setRunDetail] = useState<EvalRun | null>(null);
  const progressRef = useRef<EvalProgress[]>([]);

  const config = useMemo(
    () => evalTargetConfig(configs),
    [configs],
  );

  // opencode 控制台模型只能在 OpenCode 客户端里用（HTTP 会 429），relay 是
  // 本应用生成的内置链路，两者都无法通过 HTTP 评测，所以不进候选。
  const providerRows = useMemo(() => {
    const rows = (config?.providers ?? []).filter(
      (item) => item.id !== "relay" && item.id !== "opencode",
    );
    return rows;
  }, [config]);

  const modelIds = useMemo(() => {
    const provider = providerRows.find((item) => item.id === providerId);
    return (provider?.models ?? [])
      .filter((model) => !model.disabled)
      .map((model) => model.id);
  }, [providerRows, providerId]);

  const judgeModelIds = useMemo(() => {
    const provider = providerRows.find((item) => item.id === judgeProvider);
    return (provider?.models ?? [])
      .filter((model) => !model.disabled)
      .map((model) => model.id);
  }, [providerRows, judgeProvider]);

  const runnableProviders = useMemo(
    () =>
      providerRows
        .map((row) => ({
          row,
          enabled: row.models.filter((model) => !model.disabled).length,
        }))
        .filter((item) => item.enabled > 0),
    [providerRows],
  );

  // 计数让用户一眼看出这家为什么只有一个选项：括号里是
  // 「启用/总数」，如 `nous (1/419)`。全启用的厂商不显示括号。
  const providerOptionLabel = (row: (typeof providerRows)[number]) => {
    const enabled = row.models.filter((model) => !model.disabled).length;
    const disabled = row.models.length - enabled;
    return disabled > 0
      ? `${row.id} (${enabled}/${row.models.length})`
      : row.id;
  };

  const load = useCallback(async () => {
    try {
      const [nextBank, nextRuns] = await Promise.all([
        getEvalBank(),
        listEvalRuns(),
      ]);
      setBankView(nextBank);
      setRuns(nextRuns);
    } catch (err) {
      toast("danger", err instanceof Error ? err.message : String(err));
    }
  }, [toast]);

  useEffect(() => {
    void load();
  }, [load]);

  // 默认选第一个「有启用模型」的厂商；当前厂商一旦不在可跑列表里
  // （比如被全部禁用、被排除）就回落，避免下拉值和选项脱节。
  useEffect(() => {
    if (runnableProviders.length === 0) {
      if (providerId) setProviderId("");
      return;
    }
    if (!runnableProviders.some(({ row }) => row.id === providerId)) {
      setProviderId(runnableProviders[0].row.id);
    }
  }, [runnableProviders, providerId]);

  // 原生 select 的值不在当前厂商的模型列表里时，界面显示第一项而 state 还是旧值，
  // 提交时就报「先选厂商和模型」。模型列表变化时把无效值纠正成第一项。
  useEffect(() => {
    if (modelIds.length === 0) {
      if (modelId) setModelId("");
      return;
    }
    if (!modelIds.includes(modelId)) setModelId(modelIds[0]);
  }, [modelIds, modelId]);

  useEffect(() => {
    if (!judgeProvider) return;
    if (judgeModelIds.length === 0) {
      if (judgeModel) setJudgeModel("");
      return;
    }
    if (!judgeModelIds.includes(judgeModel)) setJudgeModel(judgeModelIds[0]);
  }, [judgeModelIds, judgeModel, judgeProvider]);

  // 评分厂商同样可能被禁用到 0 个可用模型：列表里已没有它就回落为「未配置」。
  useEffect(() => {
    if (!judgeProvider) return;
    if (!runnableProviders.some(({ row }) => row.id === judgeProvider)) {
      setJudgeProvider("");
    }
  }, [runnableProviders, judgeProvider]);

  const totalCases = useMemo(() => {
    if (!bankView) return 0;
    const cats = bankView.summary.categories;
    if (categoryPick.length === 0) {
      return profile === "smoke"
        ? cats.reduce((sum, cat) => sum + Math.min(cat.total, 5), 0)
        : cats.reduce((sum, cat) => sum + cat.total, 0);
    }
    const picked = cats.filter((cat) => categoryPick.includes(cat.id));
    return profile === "smoke"
      ? picked.reduce((sum, cat) => sum + Math.min(cat.total, 5), 0)
      : picked.reduce((sum, cat) => sum + cat.total, 0);
  }, [bankView, categoryPick, profile]);

  // Live progress: the backend emits one event per finished case registration.
  useEffect(() => {
    if (!isTauri()) return;
    let disposed = false;
    let stop: (() => void) | null = null;
    void import("@tauri-apps/api/event")
      .then(({ listen }) =>
        listen<EvalProgress>("eval-progress", (event) => {
          const payload = event.payload;
          const next = [...progressRef.current, payload];
          progressRef.current = next;
          // 每个用例只发一条事件，直接更新即可；用 rAF 会在窗口切到后台时暂停，
          // 进度数字就不再变化。
          if (!disposed) setProgress(next);
        }),
      )
      .then((fn) => {
        stop = fn;
      });
    return () => {
      disposed = true;
      stop?.();
    };
  }, []);


  const startRun = async () => {
    if (!config) return;
    if (!providerId || !modelId) {
      toast("danger", "先选厂商和模型");
      return;
    }
    setRunning(true);
    setStopping(false);
    setRunResult(null);
    progressRef.current = [];
    setProgress([]);
    try {
      const result = await runEval({
        configPath: config.file.path,
        providerId,
        modelKey: modelId,
        profile,
        categories: categoryPick,
        judgeProvider: judgeProvider || null,
        judgeModel: judgeModel || null,
      });
      setRunResult(result);
      setRuns((current) => [
        result,
        ...current.filter((run) => run.id !== result.id),
      ]);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      // 后端中止时返回固定文案；这不是错误，用户主动停止的结果不写历史。
      if (message.includes("中止")) {
        toast("info", t("eval.cancelled"));
      } else {
        toast("danger", message);
      }
    } finally {
      setRunning(false);
      setStopping(false);
    }
  };

  const stopRun = async () => {
    if (!running || stopping) return;
    setStopping(true);
    try {
      const stopped = await abortEval();
      if (!stopped) {
        setStopping(false);
        toast("info", t("eval.nothingToStop"));
      }
    } catch (err) {
      setStopping(false);
      toast("danger", err instanceof Error ? err.message : String(err));
    }
  };

  const removeRun = async (run: EvalRun) => {
    const label = `${run.provider}/${run.model} · ${showDate(run.createdAt)}`;
    if (!(await confirmAction(`${t("eval.confirmDelete")}\n${label}`))) return;
    setDeletingId(run.id);
    try {
      const next = await deleteEvalRun(run.id);
      setRuns(next);
      setRunDetail((current) => (current?.id === run.id ? null : current));
      setRunResult((current) => (current?.id === run.id ? null : current));
      toast("ok", t("eval.deleted"));
    } catch (err) {
      toast("danger", err instanceof Error ? err.message : String(err));
    } finally {
      setDeletingId(null);
    }
  };

  const onImportBank = async () => {
    try {
      const path = await pickConfigFile();
      if (!path) return;
      const view = await importEvalBank(path);
      setBankView(view);
      toast(
        "ok",
        `${t("eval.bankImported")} · ${view.summary.total} ${t("eval.bankCases")}`,
      );
    } catch (err) {
      toast("danger", err instanceof Error ? err.message : String(err));
    }
  };

  const report = runResult?.report ?? null;
  // 进度以后端事件里的 done/total 为准：它等于本次实际选题数（full 为 181），
  // 比前端按题库汇总估算的 totalCases 更准确。
  const latestProgress =
    progress.length > 0 ? progress[progress.length - 1] : null;
  const doneCount = latestProgress?.done ?? 0;
  const progressTotal = latestProgress?.total ?? totalCases;
  const barPercent =
    progressTotal > 0
      ? Math.min(100, Math.round((doneCount / progressTotal) * 100))
      : 0;
  // 条本身用未取整的宽度，181 题时也能平滑推进；文字仍显示整数百分比。
  const barWidth =
    progressTotal > 0 ? Math.min(100, (doneCount / progressTotal) * 100) : 0;

  return (
    <div className="stack">
      <div className="subtabs" role="tablist">
        {(
          [
            ["run", t("eval.tabRun")],
            ["history", t("eval.tabHistory")],
            ["bank", t("eval.tabBank")],
          ] as Array<[EvalTab, string]>
        ).map(([key, label]) => (
          <button
            key={key}
            type="button"
            role="tab"
            aria-selected={tab === key}
            className={tab === key ? "active" : ""}
            onClick={() => setTab(key)}
          >
            {label}
          </button>
        ))}
      </div>

      {!isTauri() ? (
        <div className="muted pad">
          浏览器预览只能看界面：真实评测需要在桌面应用中运行。
        </div>
      ) : null}

      {tab === "run" ? (
        <section className="panel">
          <div className="panel-head">
            <h2>{t("eval.runTitle")}</h2>
          </div>
          <p className="hint">{t("eval.runHint")}</p>

          <div className="field-row">
            <label className="field">
              <span>{t("eval.provider")}</span>
              <select
                value={providerId}
                onChange={(event) => setProviderId(event.target.value)}
              >
                {runnableProviders.length === 0 ? (
                  <option value="">{t("eval.noProviders")}</option>
                ) : (
                  runnableProviders.map(({ row }) => (
                    <option value={row.id} key={row.id}>
                      {providerOptionLabel(row)}
                    </option>
                  ))
                )}
              </select>
            </label>
            {!config && <p className="hint">{t("eval.noConfig")}</p>}
            <label className="field field-wide">
              <span>{t("eval.model")}</span>
              <select
                value={modelId}
                onChange={(event) => setModelId(event.target.value)}
                disabled={modelIds.length === 0}
              >
                {modelIds.length === 0 ? (
                  <option value="">{t("eval.noEnabledModels")}</option>
                ) : (
                  modelIds.map((id) => (
                    <option value={id} key={id}>
                      {id}
                    </option>
                  ))
                )}
              </select>
            </label>
            <label className="field">
              <span>{t("eval.profile")}</span>
              <select
                value={profile}
                onChange={(event) =>
                  setProfile(event.target.value === "full" ? "full" : "smoke")
                }
              >
                <option value="smoke">{t("eval.profileSmoke")}</option>
                <option value="full">{t("eval.profileFull")}</option>
              </select>
            </label>
          </div>

          <div className="field-row">
            <label className="field">
              <span>{t("eval.judgeModel")}</span>
              <select
                value={judgeProvider}
                onChange={(event) => setJudgeProvider(event.target.value)}
              >
                <option value="">{t("eval.noJudge")}</option>
                {runnableProviders.map(({ row }) => (
                  <option value={row.id} key={row.id}>
                    {providerOptionLabel(row)}
                  </option>
                ))}
              </select>
            </label>
            <label className="field field-wide">
              <span>&nbsp;</span>
              <select
                value={judgeModel}
                onChange={(event) => setJudgeModel(event.target.value)}
                disabled={!judgeProvider || judgeModelIds.length === 0}
              >
                {judgeProvider && judgeModelIds.length === 0 ? (
                  <option value="">{t("eval.noEnabledModels")}</option>
                ) : judgeProvider ? (
                  judgeModelIds.map((id) => (
                    <option value={id} key={id}>
                      {id}
                    </option>
                  ))
                ) : (
                  <option value="">{t("eval.judgeHint")}</option>
                )}
              </select>
            </label>
          </div>
          <p className="hint">{t("eval.judgeHint")}</p>
          <p className="hint">{t("eval.rateLimitHint")}</p>
          <p className="hint">{t("eval.providerHint")}</p>

          <h3 className="subhead">{t("eval.categories")}</h3>
          {bankView ? (
            <>
              <div className="test-models">
                {bankView.summary.categories.map((cat) => (
                  <label className="test-model" key={cat.id}>
                    <input
                      type="checkbox"
                      checked={categoryPick.includes(cat.id)}
                      onChange={(event) =>
                        setCategoryPick((current) =>
                          event.target.checked
                            ? [...current, cat.id]
                            : current.filter((item) => item !== cat.id),
                        )
                      }
                    />
                    <span title={cat.name}>
                      {cat.id} {cat.name} · {cat.total} · x{cat.weight}
                    </span>
                  </label>
                ))}
              </div>
              <div className="row-actions">
                <button
                  type="button"
                  className="btn small"
                  onClick={() =>
                    setCategoryPick(
                      bankView.summary.categories.map((cat) => cat.id),
                    )
                  }
                >
                  {t("eval.allCategories")}
                </button>
                <button
                  type="button"
                  className="btn small"
                  onClick={() => setCategoryPick(CORE_CATEGORIES.slice())}
                >
                  C5/C6/C7/C9
                </button>
                <button
                  type="button"
                  className="btn small"
                  onClick={() => setCategoryPick([])}
                >
                  {t("eval.clearCategories")}
                </button>
              </div>
            </>
          ) : null}

          <div className="row-actions">
            <button
              type="button"
              className="btn small primary"
              onClick={() => void startRun()}
              disabled={running || !providerId || !modelId}
            >
              {running ? t("eval.running") : t("eval.start")}
            </button>
            {running ? (
              <button
                type="button"
                className="btn small danger"
                onClick={() => void stopRun()}
                disabled={stopping}
              >
                {stopping ? t("eval.stopping") : t("eval.stop")}
              </button>
            ) : null}
            <span className="muted">
              {profile === "smoke" ? t("eval.profileSmoke") : t("eval.profileFull")} · ~{totalCases} {t("eval.bankCases")}
            </span>
          </div>

          {running ? (
            <div className="eval-progress">
              <div className="eval-progress-meta">
                <span>
                  {t("eval.progress")} {doneCount} / {progressTotal}
                </span>
                <span>{barPercent}%</span>
              </div>
              <div
                className="bar"
                role="progressbar"
                aria-valuemin={0}
                aria-valuemax={Math.max(progressTotal, 1)}
                aria-valuenow={doneCount}
              >
                <span style={{ width: `${barWidth}%` }} />
              </div>
            </div>
          ) : null}

          {running ? (
            <div className="test-results">
              {progress
                .slice()
                .reverse()
                .slice(0, 8)
                .map((item) => (
                  <div className="test-result-row" key={`${item.caseNo}-${item.done}`}>
                    <span className="mono">{item.caseNo}</span>
                    <Badge tone={statusTone(item.status)}>
                      {statusLabel(item.status)}
                    </Badge>
                    <span className="test-result-score">
                      {showCaseScore(item.status === "scored" ? item.score : null)}
                    </span>
                  </div>
                ))}
            </div>
          ) : null}

          {report ? (
            <>
              <ReportView
                run={runResult as EvalRun}
                t={t}
                onDetail={() => setRunDetail(runResult)}
              />
            </>
          ) : null}
        </section>
      ) : null}

      {tab === "history" ? (
        <section className="panel">
          <div className="panel-head">
            <h2>{t("eval.historyTitle")}</h2>
          </div>
          <p className="hint">{t("eval.historyHint")}</p>
          {runs.length === 0 ? (
            <div className="muted pad">{t("eval.historyEmpty")}</div>
          ) : (
            <DataTable
              label={t("eval.historyTitle")}
              rows={runs}
              rowKeyOf={(run) => run.id}
              onRowClick={(run) => setRunDetail(run)}
              columns={historyColumns(t, (run) => void removeRun(run), deletingId)}
            />
          )}
        </section>
      ) : null}

      {tab === "bank" ? (
        <section className="panel">
          <div className="panel-head">
            <h2>{t("eval.bankTitle")}</h2>
            <button
              type="button"
              className="btn small"
              onClick={() => void onImportBank()}
            >
              {t("eval.bankImport")}
            </button>
          </div>
          {bankView ? (
            <>
              <div className="scorebook-bar">
                <Badge tone="muted">
                  {t("eval.bankVersion")} {bankView.summary.version}
                </Badge>
                <Badge tone={bankView.summary.source === "bundled" ? "muted" : "accent"}>
                  {t("eval.bankSource")}{" "}
                  {bankView.summary.source === "bundled"
                    ? t("eval.bankBundled")
                    : t("eval.bankImportedTag")}
                </Badge>
                <Badge tone="muted">
                  {bankView.summary.total} {t("eval.bankCases")}
                </Badge>
                <Badge tone="muted">
                  {bankView.summary.materials} {t("eval.bankMaterials")}
                </Badge>
                {bankView.summary.updated ? (
                  <span className="muted">
                    {t("eval.updated")} {bankView.summary.updated}
                  </span>
                ) : null}
              </div>

              <p className="hint">{t("eval.localExecNote")}</p>
              <p className="hint">{t("eval.tierNote")}</p>

              <h3 className="subhead">{t("eval.categoriesTitle")}</h3>
              <DataTable
                label={t("eval.categoriesTitle")}
                rows={bankView.summary.categories}
                rowKeyOf={(cat) => cat.id}
                columns={bankColumns(t)}
              />

              <h3 className="subhead">{t("eval.judgeTypes")}</h3>
              <div className="scorebook-bar">
                {Object.entries(bankView.summary.judgeTypes).map(([kind, count]) => (
                  <Badge tone="muted" key={kind}>
                    {kind} {count}
                  </Badge>
                ))}
              </div>
            </>
          ) : (
            <div className="muted pad">{t("misc.loading")}</div>
          )}
        </section>
      ) : null}

      {runDetail ? (
        <CaseDetailDialog
          run={runDetail}
          t={t}
          onClose={() => setRunDetail(null)}
        />
      ) : null}
    </div>
  );
}

function historyColumns(
  t: (k: string) => string,
  onDelete: (run: EvalRun) => void,
  deletingId: string | null,
): DataTableColumn<EvalRun>[] {
  return [
    {
      key: "run",
      header: t("eval.runTitle"),
      min: 220,
      grow: 1.4,
      render: (run) => (
        <div className="model-stack">
          <span className="mono model-id" title={`${run.provider}/${run.model}`}>
            {run.provider}/{run.model}
          </span>
          <span className="model-name">
            {run.profile === "smoke" ? t("eval.profileSmoke") : t("eval.profileFull")}
            {run.judgeModel ? ` · judge ${run.judgeModel}` : ""}
          </span>
        </div>
      ),
    },
    {
      key: "date",
      header: t("eval.runAt"),
      min: 130,
      grow: 0.8,
      cellClassName: "mono",
      render: (run) => showDate(run.createdAt),
    },
    {
      key: "tier",
      header: t("eval.tier"),
      min: 44,
      render: (run) => (
        <Badge tone={tierTone(run.report.tier)}>{run.report.tier}</Badge>
      ),
    },
    {
      key: "weighted",
      header: t("eval.weighted"),
      min: 70,
      cellClassName: "num",
      render: (run) => showScore(run.report.weighted),
    },
    {
      key: "unweighted",
      header: t("eval.unweighted"),
      min: 70,
      cellClassName: "num",
      render: (run) => showScore(run.report.unweighted),
    },
    {
      key: "coverage",
      header: t("eval.coverage"),
      min: 70,
      cellClassName: "num",
      render: (run) => `${Math.round(run.report.coverage)}%`,
    },
    {
      key: "scored",
      header: t("eval.scoredCount"),
      min: 80,
      render: (run) =>
        `${run.report.scored}/${run.report.totalCases}`,
    },
    {
      key: "actions",
      header: t("eval.actions"),
      min: 72,
      grow: 0,
      render: (run) => (
        <button
          type="button"
          className="btn small danger"
          disabled={deletingId === run.id}
          title={t("eval.deleteHint")}
          onClick={() => onDelete(run)}
        >
          {deletingId === run.id ? t("misc.deleting") : t("eval.delete")}
        </button>
      ),
    },
  ];
}

function bankColumns(
  t: (k: string) => string,
): DataTableColumn<EvalBankView["summary"]["categories"][number]>[] {
  return [
    {
      key: "id",
      header: "ID",
      min: 50,
      cellClassName: "mono",
      render: (cat) => cat.id,
    },
    {
      key: "name",
      header: t("eval.categoriesTitle"),
      min: 160,
      grow: 1.4,
      render: (cat) => (
        <span>
          {cat.name}
          {CORE_CATEGORIES.includes(cat.id) ? (
            <Badge tone="accent" title={t("eval.tierNote")}>
              core
            </Badge>
          ) : null}
        </span>
      ),
    },
    {
      key: "weight",
      header: t("eval.weight"),
      min: 60,
      cellClassName: "num",
      render: (cat) => `${cat.weight}%`,
    },
    {
      key: "total",
      header: t("eval.bankCases"),
      min: 60,
      cellClassName: "num",
      render: (cat) => cat.total,
    },
  ];
}

/** Inline report: tier + gates + category scores of one run. */
function ReportView({
  run,
  t,
  onDetail,
}: {
  run: EvalRun;
  t: (k: string) => string;
  onDetail: () => void;
}) {
  const report = run.report;
  return (
    <div className="stack">
      <h3 className="subhead">
        {t("eval.report")} · {run.provider}/{run.model}
      </h3>
      <div className="scorebook-bar">
        <Badge tone={tierTone(report.tier)}>
          {t("eval.tier")} {report.tier}
        </Badge>
        <Badge tone="muted">
          {t("eval.weighted")} {showScore(report.weighted)}
        </Badge>
        <Badge tone="muted">
          {t("eval.unweighted")} {showScore(report.unweighted)}
        </Badge>
        <Badge tone="muted">
          {t("eval.coverage")} {Math.round(report.coverage)}%
        </Badge>
        <Badge tone="muted">
          {t("eval.scoredCount")} {report.scored}/{report.totalCases}
        </Badge>
        <button type="button" className="btn small" onClick={onDetail}>
          {t("eval.casesTitle")}
        </button>
      </div>
      <p className="hint">{t("eval.tierNote")}</p>

      <h4 className="subhead">{t("eval.gates")}</h4>
      <div className="scorebook-bar">
        {report.gates.map((gate) => (
          <Badge
            key={gate.key}
            tone={
              gate.status === "pass" ? "ok" : gate.status === "fail" ? "danger" : "muted"
            }
            title={`${gate.label}: ${gate.actual ?? "—"} / ${gate.threshold}`}
          >
            {gate.label} {gate.actual === null ? "—" : Math.round(gate.actual)}
            <span className="muted">/{gate.threshold}</span>
          </Badge>
        ))}
      </div>

      <h4 className="subhead">{t("eval.categoriesTitle")}</h4>
      <DataTable
        label={t("eval.categoriesTitle")}
        rows={report.categories}
        rowKeyOf={(cat) => cat.id}
        columns={reportCategoryColumns(t)}
      />
    </div>
  );
}

function reportCategoryColumns(
  t: (k: string) => string,
): DataTableColumn<EvalReport["categories"][number]>[] {
  return [
    {
      key: "id",
      header: "ID",
      min: 44,
      cellClassName: "mono",
      render: (cat) => cat.id,
    },
    {
      key: "name",
      header: t("eval.categories"),
      min: 150,
      grow: 1.2,
      render: (cat) => (
        <span>
          {cat.name}
          {cat.core ? <Badge tone="accent">core</Badge> : null}
        </span>
      ),
    },
    {
      key: "score",
      header: t("eval.weighted"),
      min: 70,
      cellClassName: "num",
      render: (cat) => showScore(cat.score),
    },
    {
      key: "counts",
      header: t("eval.scoredCount"),
      min: 90,
      render: (cat) => (
        <span className="muted" title={`na ${cat.na} · review ${cat.review} · error ${cat.error}`}>
          {cat.scored}/{cat.total}
          {cat.na > 0 ? ` · ${t("eval.statusNa")} ${cat.na}` : ""}
          {cat.review > 0 ? ` · ${t("eval.statusNeedsReview")} ${cat.review}` : ""}
          {cat.error > 0 ? ` · ${t("eval.statusError")} ${cat.error}` : ""}
        </span>
      ),
    },
    {
      key: "weight",
      header: t("eval.weight"),
      min: 60,
      cellClassName: "num",
      render: (cat) => `${cat.weight}%`,
    },
  ];
}

/** Per-case detail with filters: the audit trail behind a report. */
function CaseDetailDialog({
  run,
  t,
  onClose,
}: {
  run: EvalRun;
  t: (k: string) => string;
  onClose: () => void;
}) {
  const [category, setCategory] = useState("all");
  const [status, setStatus] = useState("all");
  const categories = useMemo(
    () => [...new Set(run.cases.map((item) => item.category))].sort(),
    [run.cases],
  );
  const rows = useMemo(
    () =>
      run.cases.filter((item) => {
        if (category !== "all" && item.category !== category) return false;
        if (status !== "all" && item.status !== status) return false;
        return true;
      }),
    [run.cases, category, status],
  );

  return (
    <Modal
      title={`${run.provider}/${run.model}`}
      subtitle={`${t("eval.casesTitle")} · ${showDate(run.createdAt)}`}
      onClose={onClose}
      wide
    >
      <div className="row-actions">
        <label className="field">
          <span>{t("eval.filterCategory")}</span>
          <select value={category} onChange={(event) => setCategory(event.target.value)}>
            <option value="all">{t("eval.allCategories")}</option>
            {categories.map((id) => (
              <option value={id} key={id}>
                {id}
              </option>
            ))}
          </select>
        </label>
        <label className="field">
          <span>{t("eval.filterStatus")}</span>
          <select value={status} onChange={(event) => setStatus(event.target.value)}>
            <option value="all">{t("misc.all")}</option>
            <option value="scored">{t("eval.statusScored")}</option>
            <option value="needs_review">{t("eval.statusNeedsReview")}</option>
            <option value="na">{t("eval.statusNa")}</option>
            <option value="error">{t("eval.statusError")}</option>
          </select>
        </label>
      </div>
      <CaseTable rows={rows} t={t} />
    </Modal>
  );
}

function CaseTable({
  rows,
  t,
}: {
  rows: EvalCaseVerdict[];
  t: (k: string) => string;
}) {
  const columns: DataTableColumn<EvalCaseVerdict>[] = [
    {
      key: "no",
      header: "ID",
      min: 64,
      cellClassName: "mono",
      render: (item) => item.caseNo,
    },
    {
      key: "type",
      header: t("eval.judgeTypes"),
      min: 84,
      render: (item) => <Badge tone="muted">{item.judgeType}</Badge>,
    },
    {
      key: "status",
      header: t("eval.filterStatus"),
      min: 84,
      render: (item) => (
        <Badge tone={statusTone(item.status)}>{statusLabel(item.status)}</Badge>
      ),
    },
    {
      key: "score",
      header: t("eval.weighted"),
      min: 64,
      cellClassName: "num",
      render: (item) =>
        showCaseScore(item.status === "scored" ? item.score : null),
    },
    {
      key: "detail",
      header: t("eval.casesTitle"),
      min: 260,
      grow: 2,
      render: (item) => (
        <span className="muted" title={item.detail ?? ""}>
          {item.detail ?? item.sample}
        </span>
      ),
    },
  ];
  return (
    <DataTable
      label={t("eval.casesTitle")}
      rows={rows}
      rowKeyOf={(item) => item.caseNo}
      columns={columns}
      maxHeight={520}
    />
  );
}
