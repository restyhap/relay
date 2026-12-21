import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  bootstrapEnvironment,
  checkModelAvailability,
  getModelAvailability,
  getPermanentIgnores,
  getRequestDiag,
  getSettings,
  getVersion,
  hideAllUnselectedModels,
  isTauri,
  pickProjectDir,
  revealPath,
  scanConfigs,
  updateSettings,
  vaultIds,
} from "./api";
import { shortPath } from "./format";
import { PERMANENT_IGNORES_EVENT, isWarningIgnored } from "./permanentIgnores";
import {
  LANG_CYCLE,
  LANG_LABEL,
  LANG_NAMES,
  detectLang,
  resolveLanguage,
  translate,
  type Lang,
} from "./i18n";
import type {
  ConfigSummary,
  EnvironmentReport,
  ModelAvailabilityReport,
  Page,
  PermanentIgnores,
  Settings,
} from "./types";
import { Badge } from "./components/Badge";
import { CreateConfigDialog } from "./components/CreateConfigDialog";
import { Diagnostics, type DiagView } from "./components/Diagnostics";
import { Logo } from "./components/Logo";
import { Models } from "./components/Models";
import { Overview } from "./components/Overview";
import { Chains } from "./components/Chains";
import { ProvidersPage } from "./components/ProvidersPage";
import { Sections } from "./components/Sections";
import { SettingsPage } from "./components/Settings";
import { ToastProvider, TOAST_DEFAULT_MS } from "./components/Toast";

type ThemePref = "light" | "dark" | "system";
type ResolvedTheme = "light" | "dark";

const NAV: Array<{ page: Page; key: string }> = [
  { page: "overview", key: "nav.overview" },
  { page: "providers", key: "nav.providers" },
  { page: "models", key: "nav.models" },
  { page: "policy", key: "nav.policy" },
  { page: "diagnostics", key: "nav.diagnostics" },
  { page: "agents", key: "nav.agents" },
  { page: "skills", key: "nav.skills" },
  { page: "mcp", key: "nav.mcp" },
  { page: "plugins", key: "nav.plugins" },
  { page: "advanced", key: "nav.advanced" },
  { page: "settings", key: "nav.settings" },
];

const SUBTITLE: Record<Page, string> = {
  overview: "overview.subtitle",
  providers: "providers.subtitle",
  models: "models.subtitle",
  policy: "policy.subtitle",
  diagnostics: "diag.subtitle",
  agents: "sections.agents.subtitle",
  skills: "sections.skills.subtitle",
  mcp: "sections.mcp.subtitle",
  plugins: "sections.plugins.subtitle",
  advanced: "sections.advanced.subtitle",
  settings: "settings.subtitle",
};

function readStored<T extends string>(key: string, fallback: T): T {
  try {
    const value = localStorage.getItem(key);
    return (value as T) || fallback;
  } catch {
    return fallback;
  }
}

export default function App() {
  const [lang, setLang] = useState<Lang>(() => {
    try {
      const stored = localStorage.getItem("relay.lang");
      if (stored) return resolveLanguage(stored);
    } catch {
      // ignore
    }
    return detectLang();
  });
  const [theme, setTheme] = useState<ThemePref>(() =>
    readStored("relay.theme", "light"),
  );
  const [systemDark, setSystemDark] = useState(
    () =>
      typeof window !== "undefined" &&
      Boolean(window.matchMedia?.("(prefers-color-scheme: dark)").matches),
  );
  const resolvedTheme: ResolvedTheme =
    theme === "system" ? (systemDark ? "dark" : "light") : theme;
  const [page, setPage] = useState<Page>("overview");
  const [diagView, setDiagView] = useState<DiagView>(() =>
    readStored("relay.diagView", "overview"),
  );
  const [projectDir, setProjectDir] = useState<string | null>(null);
  const [configs, setConfigs] = useState<ConfigSummary[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [version, setVersion] = useState("");
  const [reloadKey, setReloadKey] = useState(0);
  const [createOpen, setCreateOpen] = useState(false);
  const [langOpen, setLangOpen] = useState(false);
  const langRef = useRef<HTMLDivElement>(null);
  const hidingRef = useRef(false);
  const [env, setEnv] = useState<EnvironmentReport | null>(null);
  const [vaultKeys, setVaultKeys] = useState<string[]>([]);
  const [runtimeProblems, setRuntimeProblems] = useState(0);
  const [permanent, setPermanent] = useState<PermanentIgnores | null>(null);
  const [availability, setAvailability] =
    useState<ModelAvailabilityReport | null>(null);
  const [availabilityChecking, setAvailabilityChecking] = useState(false);
  const availabilityRef = useRef(false);
  const [toastMs, setToastMs] = useState<number>(TOAST_DEFAULT_MS);

  const t = useCallback((key: string) => translate(lang, key), [lang]);

  /** 后台跑一次模型可用性检测；同一时间只允许一个任务。 */
  const runAvailabilityCheck = useCallback(async () => {
    if (!isTauri() || availabilityRef.current) return;
    availabilityRef.current = true;
    setAvailabilityChecking(true);
    try {
      const report = await checkModelAvailability(projectDir);
      setAvailability(report);
    } catch {
      // 检测失败不打扰用户：保留上一次结果，下一天再试。
    } finally {
      availabilityRef.current = false;
      setAvailabilityChecking(false);
    }
  }, [projectDir]);

  // 应用启动（以及切换项目）时：先显示上次结果，随后立即后台重跑一次。
  useEffect(() => {
    if (!env?.opencode || !configs.some((config) => config.file.exists)) return;
    let alive = true;
    void (async () => {
      try {
        const cached = await getModelAvailability();
        if (alive) setAvailability(cached);
      } catch {
        // 缓存读取失败时保留 null；下面的检测仍会执行。
      }
      if (alive) await runAvailabilityCheck();
    })();
    return () => {
      alive = false;
    };
  }, [env?.opencode, configs.length, projectDir, runAvailabilityCheck]);

  // 后台调度器（周期扫描 / 运行时 not_found 复核）广播的生命周期结果：
  // 实时更新概览，并在发生自动禁用或新模型入池时重扫配置。
  useEffect(() => {
    if (!isTauri()) return;
    let alive = true;
    let unlisten: (() => void) | null = null;
    void import("@tauri-apps/api/event")
      .then(({ listen }) =>
        listen<ModelAvailabilityReport>("lifecycle-changed", (event) => {
          if (!alive) return;
          const payload = event.payload;
          setAvailability(payload);
          const newCandidate = (payload.candidates ?? []).some(
            (candidate) =>
              candidate.firstSeen != null && candidate.firstSeen === payload.checkedAt,
          );
          if ((payload.autoDisabled?.length ?? 0) > 0 || newCandidate) {
            setReloadKey((value) => value + 1);
          }
        }),
      )
      .then((off) => {
        if (alive) unlisten = off;
        else off();
      })
      .catch(() => {
        // 非 Tauri 环境或事件 API 不可用：保留手动/启动检查。
      });
    return () => {
      alive = false;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    if (!langOpen) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") setLangOpen(false);
    };
    const onDown = (event: MouseEvent) => {
      if (!langRef.current?.contains(event.target as Node)) setLangOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
    };
  }, [langOpen]);

  useEffect(() => {
    document.documentElement.dataset.theme = resolvedTheme;
    document.documentElement.lang = lang === "zh" ? "zh-CN" : lang;
    try {
      localStorage.setItem("relay.theme", theme);
      localStorage.setItem("relay.lang", lang);
    } catch {
      // localStorage may be unavailable in hardened webviews.
    }
  }, [resolvedTheme, theme, lang]);

  useEffect(() => {
    if (!window.matchMedia) return;
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const onChange = () => setSystemDark(media.matches);
    setSystemDark(media.matches);
    media.addEventListener("change", onChange);
    return () => media.removeEventListener("change", onChange);
  }, []);

  useEffect(() => {
    void getVersion().then(setVersion).catch(() => setVersion(""));
    void getSettings()
      .then((settings) => {
        setLang(resolveLanguage(settings.language));
        if (
          settings.theme === "dark" ||
          settings.theme === "light" ||
          settings.theme === "system"
        ) {
          setTheme(settings.theme);
        }
        if (typeof settings.toastMs === "number") setToastMs(settings.toastMs);
      })
      .catch(() => {});
  }, []);

  useEffect(() => {
    function onSettings(event: Event) {
      const settings = (event as CustomEvent<Settings>).detail;
      if (settings?.language) {
        setLang(resolveLanguage(settings.language));
      }
      if (
        settings?.theme === "dark" ||
        settings?.theme === "light" ||
        settings?.theme === "system"
      ) {
        setTheme(settings.theme);
      }
      if (typeof settings?.toastMs === "number") setToastMs(settings.toastMs);
    }
    window.addEventListener("relay:settings", onSettings);
    return () => window.removeEventListener("relay:settings", onSettings);
  }, []);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    const started = Date.now();
    try {
      const environment = await bootstrapEnvironment(projectDir);
      setEnv(environment);
      const result = await scanConfigs(projectDir);
      const elapsed = Date.now() - started;
      if (elapsed < 380) {
        await new Promise((resolve) => setTimeout(resolve, 380 - elapsed));
      }
      setConfigs(result);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, [projectDir]);

  useEffect(() => {
    void load();
  }, [load, reloadKey]);

  // OpenCode shows built-in models that are absent from the config. Sweep the
  // global config once after each scan and add disabled entries for anything
  // Relay did not select, so the TUI cannot surprise the user with new models.
  useEffect(() => {
    const globalPath = configs.find(
      (config) => config.file.exists && config.file.scope === "global",
    )?.file.path;
    if (!globalPath || hidingRef.current) return;
    hidingRef.current = true;
    void hideAllUnselectedModels(globalPath)
      .then((added) => {
        if (added > 0) setReloadKey((value) => value + 1);
      })
      .catch(() => {})
      .finally(() => {
        hidingRef.current = false;
      });
  }, [configs]);

  useEffect(() => {
    void vaultIds()
      .then(setVaultKeys)
      .catch(() => setVaultKeys([]));
  }, [configs, reloadKey]);

  // Runtime chain problems live in the gateway log, outside the config scan;
  // poll it so the 配置诊断 badge reflects failures as they happen, and update
  // instantly when that page refreshes or clears the log.
  useEffect(() => {
    if (!isTauri()) return;
    let alive = true;
    const apply = (count: number) => {
      if (alive) setRuntimeProblems(count);
    };
    const poll = async () => {
      try {
        const snapshot = await getRequestDiag(1);
        apply(snapshot.summary.totals.affectedModels);
      } catch {
        // Diagnostics are best-effort; never break the shell over them.
      }
    };
    const onDiag = (event: Event) => {
      const detail = (event as CustomEvent<number>).detail;
      if (typeof detail === "number") apply(detail);
    };
    void poll();
    const timer = window.setInterval(poll, 5000);
    window.addEventListener("relay:request-diag", onDiag);
    return () => {
      alive = false;
      window.clearInterval(timer);
      window.removeEventListener("relay:request-diag", onDiag);
    };
  }, []);

  useEffect(() => {
    if (!isTauri()) return;
    void getPermanentIgnores()
      .then(setPermanent)
      .catch(() => setPermanent(null));
  }, [reloadKey]);

  useEffect(() => {
    const onPermanent = (event: Event) => {
      const next = (event as CustomEvent<PermanentIgnores>).detail;
      if (next) setPermanent(next);
    };
    window.addEventListener(PERMANENT_IGNORES_EVENT, onPermanent);
    return () => window.removeEventListener(PERMANENT_IGNORES_EVENT, onPermanent);
  }, []);

  const warningCount = useMemo(
    () =>
      configs.reduce(
        (sum, config) =>
          sum +
          config.warnings.filter(
            (warning) =>
              !isWarningIgnored(permanent, config.file.path, warning),
          ).length +
          (config.parseError ? 1 : 0),
        0,
      ),
    [configs, permanent],
  );

  const providerCount = useMemo(() => {
    const ids = new Set(
      configs.flatMap((config) =>
        config.providers
          .filter((provider) => provider.authOk !== false)
          .map((provider) => provider.id),
      ),
    );
    for (const id of vaultKeys) ids.add(id);
    return ids.size;
  }, [configs, vaultKeys]);

  async function chooseProject() {
    try {
      const dir = await pickProjectDir();
      if (dir) setProjectDir(dir);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function persistLang(next: Lang) {
    setLang(next);
    try {
      const settings = await getSettings();
      await updateSettings({ ...settings, language: next });
    } catch {
      // Keep the local choice even if settings cannot be persisted.
    }
  }

  async function persistTheme(next: ThemePref) {
    setTheme(next);
    try {
      const settings = await getSettings();
      await updateSettings({ ...settings, theme: next });
    } catch {
      // Keep the local choice even if settings cannot be persisted.
    }
  }

  function updateEnvironment(next: EnvironmentReport) {
    setEnv(next);
    if (next.configCreated) {
      setReloadKey((value) => value + 1);
    }
  }

  function countsFor(page: Page): number | null {
    if (page === "providers") return providerCount;
    if (page === "diagnostics") return warningCount + runtimeProblems;
    if (page === "overview") return configs.filter((config) => config.file.exists).length;
    return null;
  }

  return (
    <ToastProvider durationMs={toastMs}>
      <div className="app">
      <aside className="sidebar">
        <div className="brand">
          <Logo size={30} withWordmark />
        </div>

        <nav className="nav">
          {NAV.map((item) => (
            <button
              key={item.page}
              type="button"
              className={`nav-item ${page === item.page ? "active" : ""}`}
              onClick={() => setPage(item.page)}
            >
              <span className={`nav-glyph glyph-${item.page}`} aria-hidden />
              <span className="nav-label">{t(item.key)}</span>
              {countsFor(item.page) !== null ? (
                <span className="nav-count">{countsFor(item.page)}</span>
              ) : null}
            </button>
          ))}
        </nav>

        <div className="sidebar-foot">
          {!isTauri() ? (
            <div className="foot-row">
              <Badge tone="muted">{t("misc.preview")}</Badge>
            </div>
          ) : null}
          <div className="foot-row">
            <div className="lang-picker" ref={langRef}>
              <button
                type="button"
                className="ghost-btn lang-trigger"
                onClick={() => setLangOpen((value) => !value)}
                title={t("misc.language")}
                aria-haspopup="listbox"
                aria-expanded={langOpen}
              >
                <span>{LANG_LABEL[lang]}</span>
                <span className="lang-caret" aria-hidden>
                  ▾
                </span>
              </button>
              {langOpen ? (
                <div
                  className="lang-menu"
                  role="listbox"
                  aria-label={t("misc.language")}
                >
                    {LANG_CYCLE.map((code) => (
                      <button
                        key={code}
                        type="button"
                        role="option"
                        aria-selected={code === lang}
                        className={`lang-option ${code === lang ? "active" : ""}`}
                        onClick={() => {
                          setLangOpen(false);
                          void persistLang(code);
                        }}
                      >
                        <span className="lang-name">{LANG_NAMES[code]}</span>
                        <span className="mono lang-code">
                          {code.toUpperCase()}
                        </span>
                        <span className="lang-check" aria-hidden>
                          {code === lang ? "✓" : ""}
                        </span>
                      </button>
                    ))}
                </div>
              ) : null}
            </div>
            <span className="version mono">
              {t("misc.version")} {version || "—"}
            </span>
          </div>
        </div>
      </aside>

      <main className="main">
        <header className="topbar">
          <div className="topbar-path">
            <span className="eyebrow">{t("top.project")}</span>
            <span className="mono path" title={projectDir ?? undefined}>
              {projectDir ? shortPath(projectDir) : t("top.cwd")}
            </span>
          </div>
          <div className="topbar-actions">
            <div className="theme-switch" role="group" aria-label={t("misc.theme")}>
              <button
                type="button"
                className={theme === "light" ? "active" : ""}
                aria-pressed={theme === "light"}
                title={t("misc.day")}
                onClick={() => void persistTheme("light")}
              >
                ☀ <span>{t("misc.day")}</span>
              </button>
              <button
                type="button"
                className={theme === "dark" ? "active" : ""}
                aria-pressed={theme === "dark"}
                title={t("misc.night")}
                onClick={() => void persistTheme("dark")}
              >
                ☾ <span>{t("misc.night")}</span>
              </button>
              <button
                type="button"
                className={theme === "system" ? "active" : ""}
                aria-pressed={theme === "system"}
                title={t("misc.system")}
                onClick={() => void persistTheme("system")}
              >
                ◐ <span>{t("misc.system")}</span>
              </button>
            </div>
            <button type="button" className="btn" onClick={chooseProject}>
              {t("action.pick")}
            </button>
            <button
              type="button"
              className="btn primary"
              onClick={() => setReloadKey((v) => v + 1)}
              disabled={loading}
            >
              {loading ? <span className="spinner small" aria-hidden /> : null}
              {loading ? t("misc.loading") : t("action.refresh")}
            </button>
          </div>
        </header>

        <div className={`loading-bar ${loading ? "active" : ""}`} aria-hidden />

        <div className="content">
          <div className="page-head">
            <div className="page-head-text">
              <h1>{t(`nav.${page}`)}</h1>
              <p>{t(SUBTITLE[page])}</p>
            </div>
            {page === "settings" ? (
              <span className="autosave-chip" title={t("settings.autoSaveHint")}>
                <span className="autosave-dot" aria-hidden />
                {t("settings.autoSave")}
              </span>
            ) : null}
          </div>

          {error ? (
            <div className="banner error">
              <div>
                <strong>{t("misc.error")}</strong>
                <p className="mono">{error}</p>
              </div>
              <button type="button" className="btn" onClick={() => setReloadKey((v) => v + 1)}>
                {t("action.retry")}
              </button>
            </div>
          ) : null}

          {loading && !configs.length ? (
            <div className="loading">
              <span className="spinner" aria-hidden />
              {t("misc.loading")}
            </div>
          ) : null}

          {!loading || configs.length ? (
            <>
              {page === "overview" ? (
                <Overview
                  configs={configs}
                  permanent={permanent}
                  t={t}
                  onPick={chooseProject}
                  onCreate={() => setCreateOpen(true)}
                  onReveal={(path) => void revealPath(path)}
                  onDiagnostics={() => setPage("diagnostics")}
                  env={env}
                  onEnvironment={updateEnvironment}
                  availability={availability}
                  availabilityChecking={availabilityChecking}
                  onCheckAvailability={() => void runAvailabilityCheck()}
                  onAvailabilityChange={setAvailability}
                  onApplied={() => setReloadKey((value) => value + 1)}
                />
              ) : null}
              {page === "providers" ? (
                <ProvidersPage
                  configs={configs}
                  t={t}
                  onApplied={() => setReloadKey((value) => value + 1)}
                />
              ) : null}
              {page === "models" ? (
                <Models configs={configs} projectDir={projectDir} t={t} />
              ) : null}
              {page === "policy" ? (
                <Chains
                  configs={configs}
                  projectDir={projectDir}
                  t={t}
                  onApplied={() => setReloadKey((v) => v + 1)}
                />
              ) : null}
              {page === "diagnostics" ? (
                <Diagnostics
                  configs={configs}
                  permanent={permanent}
                  onPermanentChange={setPermanent}
                  t={t}
                  onApplied={() => setReloadKey((value) => value + 1)}
                  view={diagView}
                  onViewChange={(next) => {
                    setDiagView(next);
                    try {
                      localStorage.setItem("relay.diagView", next);
                    } catch {
                      // localStorage may be unavailable in hardened webviews.
                    }
                  }}
                />
              ) : null}
              {page === "agents" ||
              page === "skills" ||
              page === "mcp" ||
              page === "plugins" ||
              page === "advanced" ? (
                <Sections
                  kind={page}
                  configs={configs}
                  t={t}
                  onApplied={() => setReloadKey((value) => value + 1)}
                />
              ) : null}
              {page === "settings" ? (
                <SettingsPage
                  t={t}
                  projectDir={projectDir}
                  configs={configs}
                  onConfigChanged={() => setReloadKey((value) => value + 1)}
                />
              ) : null}
            </>
          ) : null}
        </div>
      </main>

      {createOpen ? (
        <CreateConfigDialog
          globalPath={
            configs.find((config) => config.file.scope === "global")?.file.path ??
            "~/.config/opencode/opencode.jsonc"
          }
          projectDir={projectDir}
          t={t}
          onClose={() => setCreateOpen(false)}
          onCreated={() => {
            setCreateOpen(false);
            setReloadKey((value) => value + 1);
          }}
        />
      ) : null}
      </div>
    </ToastProvider>
  );
}
