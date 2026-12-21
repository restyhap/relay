import { useEffect, useRef, useState } from "react";
import {
  getAppPaths,
  getSettings,
  getVersion,
  gatewayStatus,
  revealPath,
  startGateway,
  stopGateway,
  updateSettings,
} from "../api";
import { shortPath } from "../format";
import type { AppPaths, GatewayStatus, Settings } from "../types";
import { Badge } from "./Badge";
import { copyText } from "../clipboard";
import { ConfigTransfer } from "./ConfigTransfer";
import { useToast, useToastMessage } from "./Toast";
import type { ConfigSummary } from "../types";

export function SettingsPage({
  t,
  projectDir,
  configs,
  onConfigChanged,
}: {
  t: (k: string) => string;
  projectDir: string | null;
  configs: ConfigSummary[];
  onConfigChanged: () => void;
}) {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [paths, setPaths] = useState<AppPaths | null>(null);
  const [version, setVersion] = useState("");
  const [gateway, setGateway] = useState<GatewayStatus | null>(null);
  const [gatewayBusy, setGatewayBusy] = useState(false);
  const setError = useToastMessage("danger");
  const dirtyRef = useRef(false);
  const pendingRef = useRef<Settings | null>(null);
  const toast = useToast();

  useEffect(() => {
    void Promise.all([getSettings(), getAppPaths(), getVersion()])
      .then(([nextSettings, nextPaths, nextVersion]) => {
        setSettings(nextSettings);
        setPaths(nextPaths);
        setVersion(nextVersion);
      })
      .catch((err) => setError(err instanceof Error ? err.message : String(err)));
    void gatewayStatus()
      .then(setGateway)
      .catch(() => setGateway(null));
  }, []);

  function flash(text: string) {
    toast("ok", text);
  }

  function patch(update: Partial<Settings>) {
    if (!settings) return;
    const next = { ...settings, ...update };
    dirtyRef.current = true;
    pendingRef.current = next;
    setError(null);
    setSettings(next);
  }

  // Persist changes shortly after the last edit. No save button.
  useEffect(() => {
    if (!settings || !dirtyRef.current) return;
    const snapshot = settings;
    const timer = window.setTimeout(() => {
      dirtyRef.current = false;
      pendingRef.current = null;
      void updateSettings(snapshot)
        .then((saved) => {
          if (dirtyRef.current) return;
          setSettings(saved);
          window.dispatchEvent(new CustomEvent("relay:settings", { detail: saved }));
          flash(t("settings.saved"));
        })
        .catch((err) => {
          pendingRef.current = snapshot;
          dirtyRef.current = true;
          setError(err instanceof Error ? err.message : String(err));
        });
    }, 400);
    return () => window.clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [settings]);

  useEffect(
    () => () => {
      const pending = pendingRef.current;
      if (pending) {
        // Leaving the page before the debounce finishes: flush immediately.
        void updateSettings(pending)
          .then((saved) =>
            window.dispatchEvent(
              new CustomEvent("relay:settings", { detail: saved }),
            ),
          )
          .catch(() => {});
      }
    },
    [],
  );

  async function toggleGateway() {
    if (!settings) return;
    setGatewayBusy(true);
    setError(null);
    try {
      if (gateway) {
        await stopGateway();
        setGateway(null);
        toast("ok", t("settings.gatewayStopped"));
      } else {
        dirtyRef.current = false;
        const saved = await updateSettings(settings);
        setSettings(saved);
        const status = await startGateway(projectDir);
        setGateway(status);
        toast("ok", t("settings.gatewayStarted"));
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setGatewayBusy(false);
    }
  }

  if (!settings) {
    return (
      <div className="loading">
        <span className="spinner" aria-hidden />
        {t("misc.loading")}
      </div>
    );
  }

  const trayOff = !settings.showTray;

  return (
    <div className="stack">
      <section className="panel">
        <div className="panel-head">
          <h2>{t("settings.general")}</h2>
          <Badge tone="muted">{t("settings.needsRestartHint")}</Badge>
        </div>

        <div className="form-grid">
          <label className="field">
            <span>{t("misc.language")}</span>
            <select
              value={settings.language}
              onChange={(event) => patch({ language: event.target.value })}
            >
              <option value="auto">{t("misc.system")}</option>
              <option value="zh">简体中文</option>
              <option value="en">English</option>
              <option value="ko">한국어 (beta)</option>
              <option value="fr">Français (beta)</option>
              <option value="de">Deutsch (beta)</option>
              <option value="es">Español (beta)</option>
            </select>
          </label>
          <label className="field">
            <span>{t("misc.theme")}</span>
            <select
              value={settings.theme}
              onChange={(event) => patch({ theme: event.target.value })}
            >
              <option value="light">{t("misc.day")}</option>
              <option value="dark">{t("misc.night")}</option>
              <option value="system">{t("misc.system")}</option>
            </select>
          </label>
          <label className="field">
            <span>{t("settings.toastDuration")}</span>
            <select
              value={String(settings.toastMs)}
              onChange={(event) => patch({ toastMs: Number(event.target.value) })}
            >
              <option value="1000">1s</option>
              <option value="2000">2s</option>
              <option value="3000">3s</option>
              <option value="5000">5s</option>
            </select>
          </label>
        </div>
        <p className="hint">{t("settings.toastHint")}</p>

        <h3 className="subhead">{t("settings.startup")}</h3>
        <div className="toggle-grid">
          <label className="check">
            <input
              type="checkbox"
              checked={settings.autostart}
              onChange={(event) => patch({ autostart: event.target.checked })}
            />
            <span>{t("settings.autostart")}</span>
          </label>
          <label className="check">
            <input
              type="checkbox"
              checked={settings.showTray}
              onChange={(event) =>
                patch({
                  showTray: event.target.checked,
                  ...(event.target.checked
                    ? {}
                    : { startHidden: false, closeToTray: false }),
                })
              }
            />
            <span>{t("settings.showTray")}</span>
          </label>
          <label className={`check ${trayOff ? "disabled" : ""}`}>
            <input
              type="checkbox"
              checked={settings.startHidden}
              disabled={trayOff}
              onChange={(event) => patch({ startHidden: event.target.checked })}
            />
            <span>{t("settings.startHidden")}</span>
          </label>
          <label className={`check ${trayOff ? "disabled" : ""}`}>
            <input
              type="checkbox"
              checked={settings.closeToTray}
              disabled={trayOff}
              onChange={(event) => patch({ closeToTray: event.target.checked })}
            />
            <span>{t("settings.closeToTray")}</span>
          </label>
          <label className="check">
            <input
              type="checkbox"
              checked={settings.notifications}
              onChange={(event) => patch({ notifications: event.target.checked })}
            />
            <span>{t("settings.notifications")}</span>
          </label>
        </div>

        {settings.autostart && version.includes("-dev") ? (
          <p className="hint">{t("settings.autostartDevHint")}</p>
        ) : null}
      </section>

      <section className="panel">
        <div className="panel-head">
          <h2>{t("settings.lifecycle")}</h2>
        </div>
        <p className="hint">{t("settings.lifecycleHint")}</p>
        <div className="toggle-grid">
          <label className="check">
            <input
              type="checkbox"
              checked={settings.lifecycle.scanEnabled}
              onChange={(event) =>
                patch({
                  lifecycle: {
                    ...settings.lifecycle,
                    scanEnabled: event.target.checked,
                  },
                })
              }
            />
            <span>{t("settings.lifecycle.scanEnabled")}</span>
          </label>
          <label className="check">
            <input
              type="checkbox"
              checked={settings.lifecycle.autoDisable}
              onChange={(event) =>
                patch({
                  lifecycle: {
                    ...settings.lifecycle,
                    autoDisable: event.target.checked,
                  },
                })
              }
            />
            <span>{t("settings.lifecycle.autoDisable")}</span>
          </label>
          <label className="check">
            <input
              type="checkbox"
              checked={settings.lifecycle.autoAdd}
              onChange={(event) =>
                patch({
                  lifecycle: {
                    ...settings.lifecycle,
                    autoAdd: event.target.checked,
                  },
                })
              }
            />
            <span>{t("settings.lifecycle.autoAdd")}</span>
          </label>
        </div>
        <div className="form-grid">
          <label className="field">
            <span>{t("settings.lifecycle.interval")}</span>
            <input
              type="number"
              min={1}
              max={168}
              value={settings.lifecycle.scanIntervalHours}
              onChange={(event) =>
                patch({
                  lifecycle: {
                    ...settings.lifecycle,
                    scanIntervalHours: Math.max(
                      1,
                      Math.min(168, Number(event.target.value) || 6),
                    ),
                  },
                })
              }
            />
          </label>
          <label className="field">
            <span>{t("settings.lifecycle.confirmMisses")}</span>
            <input
              type="number"
              min={1}
              max={5}
              value={settings.lifecycle.confirmMisses}
              onChange={(event) =>
                patch({
                  lifecycle: {
                    ...settings.lifecycle,
                    confirmMisses: Math.max(
                      1,
                      Math.min(5, Number(event.target.value) || 2),
                    ),
                  },
                })
              }
            />
          </label>
          <label className="field">
            <span>{t("settings.lifecycle.autoEnable")}</span>
            <select
              value={settings.lifecycle.autoEnable}
              onChange={(event) =>
                patch({
                  lifecycle: {
                    ...settings.lifecycle,
                    autoEnable: event.target.value,
                  },
                })
              }
            >
              <option value="free">{t("settings.lifecycle.autoEnable.free")}</option>
              <option value="none">{t("settings.lifecycle.autoEnable.none")}</option>
            </select>
          </label>
        </div>
      </section>

      <section className="panel">
        <div className="panel-head">
          <h2>{t("settings.writeback")}</h2>
        </div>
        <div className="form-grid">
          <label className="field">
            <span>{t("settings.scope")}</span>
            <select
              value={settings.writeback.scope}
              onChange={(event) =>
                patch({
                  writeback: { ...settings.writeback, scope: event.target.value },
                })
              }
            >
              <option value="global">{t("scope.global")}</option>
              <option value="project">{t("scope.project")}</option>
              <option value="both">{t("settings.both")}</option>
            </select>
          </label>
          <label className="field">
            <span>{t("settings.backups")}</span>
            <input
              type="number"
              min={1}
              max={200}
              value={settings.writeback.backups}
              onChange={(event) =>
                patch({
                  writeback: {
                    ...settings.writeback,
                    backups: Number(event.target.value) || 20,
                  },
                })
              }
            />
          </label>
        </div>
        <label className="check">
          <input
            type="checkbox"
            checked={settings.writeback.verify}
            onChange={(event) =>
              patch({
                writeback: { ...settings.writeback, verify: event.target.checked },
              })
            }
          />
          <span>{t("settings.verify")}</span>
        </label>
      </section>

      <ConfigTransfer configs={configs} t={t} onApplied={onConfigChanged} />

      <section className="panel">
        <div className="panel-head">
          <h2>{t("settings.scoring")}</h2>
        </div>
        <div className="toggle-grid">
          <label className="check">
            <input
              type="checkbox"
              checked={settings.scoring.showLowConfidence}
              onChange={(event) =>
                patch({
                  scoring: {
                    ...settings.scoring,
                    showLowConfidence: event.target.checked,
                  },
                })
              }
            />
            <span>{t("settings.showLow")}</span>
          </label>
          <label className="check">
            <input
              type="checkbox"
              checked={settings.scoring.showInferred}
              onChange={(event) =>
                patch({
                  scoring: {
                    ...settings.scoring,
                    showInferred: event.target.checked,
                  },
                })
              }
            />
            <span>{t("settings.showInferred")}</span>
          </label>
          <label className="check">
            <input
              type="checkbox"
              checked={settings.scoring.decay}
              onChange={(event) =>
                patch({
                  scoring: { ...settings.scoring, decay: event.target.checked },
                })
              }
            />
            <span>{t("settings.decay")}</span>
          </label>
        </div>
      </section>

      <section className="panel">
        <div className="panel-head">
          <h2>{t("settings.gateway")}</h2>
          <div className="row-actions" style={{ margin: 0 }}>
            <Badge tone={gateway ? "ok" : "muted"}>
              {gateway ? t("settings.gatewayRunning") : t("settings.gatewayStopped")}
            </Badge>
            <button
              type="button"
              className="btn small"
              onClick={() => void toggleGateway()}
              disabled={gatewayBusy}
            >
              {gatewayBusy
                ? t("misc.loading")
                : gateway
                  ? t("settings.gatewayStop")
                  : t("settings.gatewayStart")}
            </button>
          </div>
        </div>
        <div className="form-grid">
          <label className="field">
            <span>{t("settings.gatewayPort")}</span>
            <input
              type="number"
              min={1024}
              max={65535}
              value={settings.gateway.port}
              onChange={(event) =>
                patch({
                  gateway: { ...settings.gateway, port: Number(event.target.value) || 4010 },
                })
              }
            />
          </label>
          <label className="field">
            <span>{t("settings.gatewayBind")}</span>
            <input
              value={settings.gateway.bind}
              onChange={(event) =>
                patch({ gateway: { ...settings.gateway, bind: event.target.value } })
              }
              className="mono"
            />
          </label>
          <label className="field field-wide">
            <span>{t("settings.gatewayToken")}</span>
            <div className="inline-field">
              <input
                value={settings.gateway.token}
                onChange={(event) =>
                  patch({ gateway: { ...settings.gateway, token: event.target.value } })
                }
                className="mono"
              />
              <button
                type="button"
                className="btn small"
                onClick={() => void copyText(settings.gateway.token)}
              >
                {t("settings.copy")}
              </button>
            </div>
          </label>
        </div>
        <div className="form-grid">
          <label className="field">
            <span>{t("settings.gatewayRetry")}</span>
            <input
              type="number"
              min={0}
              max={10}
              value={settings.gateway.retry}
              onChange={(event) =>
                patch({
                  gateway: { ...settings.gateway, retry: Number(event.target.value) || 0 },
                })
              }
            />
          </label>
          <label className="field">
            <span>{t("settings.gatewayConnectTimeout")}</span>
            <input
              type="number"
              min={1}
              max={60}
              value={settings.gateway.connectTimeoutSecs}
              onChange={(event) =>
                patch({
                  gateway: {
                    ...settings.gateway,
                    connectTimeoutSecs: Number(event.target.value) || 8,
                  },
                })
              }
            />
          </label>
          <label className="field">
            <span title={t("settings.gatewayTimeoutHint")}>
              {t("settings.gatewayTimeout")}
            </span>
            <input
              type="number"
              min={5}
              max={600}
              value={settings.gateway.timeoutSecs}
              onChange={(event) =>
                patch({
                  gateway: {
                    ...settings.gateway,
                    timeoutSecs: Number(event.target.value) || 120,
                  },
                })
              }
            />
          </label>
          <label className="field">
            <span>{t("settings.gatewayBreaker")}</span>
            <input
              type="number"
              min={1}
              max={20}
              value={settings.gateway.breakerThreshold}
              onChange={(event) =>
                patch({
                  gateway: {
                    ...settings.gateway,
                    breakerThreshold: Number(event.target.value) || 5,
                  },
                })
              }
            />
          </label>
          <label className="field">
            <span>{t("settings.gatewayCooldown")}</span>
            <input
              type="number"
              min={1}
              max={600}
              value={settings.gateway.breakerCooldownSecs}
              onChange={(event) =>
                patch({
                  gateway: {
                    ...settings.gateway,
                    breakerCooldownSecs: Number(event.target.value) || 30,
                  },
                })
              }
            />
          </label>
        </div>
        <label className="check">
          <input
            type="checkbox"
            checked={settings.gateway.allowAnonymous}
            onChange={(event) =>
              patch({
                gateway: { ...settings.gateway, allowAnonymous: event.target.checked },
              })
            }
          />
          <span>{t("settings.gatewayAnonymous")}</span>
        </label>
        <label className="check">
          <input
            type="checkbox"
            checked={settings.gateway.autostart}
            onChange={(event) =>
              patch({ gateway: { ...settings.gateway, autostart: event.target.checked } })
            }
          />
          <span>{t("settings.gatewayAutostart")}</span>
        </label>
        <p className="hint">{t("settings.gatewayHint")}</p>
        {gateway ? (
          <div className="scorebook-bar">
            <Badge tone="muted">:{gateway.port}</Badge>
            <Badge tone="muted">
              {t("settings.gatewayRequests")} {gateway.stats.requests}
            </Badge>
            <Badge tone="muted">
              {t("settings.gatewayFailures")} {gateway.stats.failures}
            </Badge>
            <span className="muted">{gateway.order.join(" → ")}</span>
          </div>
        ) : null}
      </section>

      <section className="panel">
        <div className="panel-head">
          <h2>{t("settings.paths")}</h2>
        </div>
        {paths ? (
          <div className="path-list">
            {(
              [
                ["dataDir", paths.dataDir],
                ["cacheDir", paths.cacheDir],
                ["settingsFile", paths.settingsFile],
                ["catalogFile", paths.catalogFile],
                ["scoresFile", paths.scoresFile],
                ["pipelinesFile", paths.pipelinesFile],
                ["snapshotsDir", paths.snapshotsDir],
              ] as Array<[string, string]>
            ).map(([key, value]) => (
              <div className="path-row" key={key}>
                <span className="mono muted path-key">{key}</span>
                <span className="mono path-value" title={value}>
                  {shortPath(value)}
                </span>
                <button
                  type="button"
                  className="link-btn"
                  onClick={() => void revealPath(value)}
                >
                  {t("action.openFolder")}
                </button>
              </div>
            ))}
          </div>
        ) : null}
      </section>

      <section className="panel">
        <div className="panel-head">
          <h2>{t("settings.about")}</h2>
          <Badge tone="accent">v{version}</Badge>
        </div>
        <div className="about">
          <div className="about-brand">
            <strong>Relay</strong>
            <span className="muted"> for OpenCode</span>
          </div>
          <p className="hint">{t("settings.aboutBody")}</p>
          <div className="about-meta">
            <div className="about-row">
              <span className="muted">{t("settings.aboutBuild")}</span>
              <span className="mono">Tauri 2 · Rust · React 19</span>
            </div>
            <div className="about-row">
              <span className="muted">{t("settings.aboutId")}</span>
              <span className="mono">io.github.resty.relay</span>
            </div>
            <div className="about-row">
              <span className="muted">{t("settings.aboutData")}</span>
              <span className="mono" title={paths?.dataDir}>
                {paths ? shortPath(paths.dataDir) : "—"}
              </span>
            </div>
            <div className="about-row">
              <span className="muted">{t("settings.aboutLicense")}</span>
              <span>{t("settings.aboutLicenseValue")}</span>
            </div>
          </div>
          <div className="row-actions">
            <Badge tone="accent">{t("settings.aboutCompat")}</Badge>
            <Badge tone="muted">{t("settings.aboutGateway")}</Badge>
            <Badge tone="muted">{t("settings.aboutI18n")}</Badge>
          </div>
        </div>
      </section>
    </div>
  );
}
