import { useState } from "react";
import { bootstrapEnvironment, confirmAction, installOpencode } from "../api";
import { shortPath } from "../format";
import type { EnvironmentReport, InstallResult } from "../types";
import { Badge } from "./Badge";
import { useToastMessage } from "./Toast";

export function EnvironmentSetup({
  env,
  t,
  onEnvironment,
}: {
  env: EnvironmentReport;
  t: (k: string) => string;
  onEnvironment: (env: EnvironmentReport) => void;
}) {
  const [installing, setInstalling] = useState(false);
  const [result, setResult] = useState<InstallResult | null>(null);
  const setError = useToastMessage("danger");

  async function install() {
    if (!(await confirmAction(t("env.confirmInstall")))) return;
    setInstalling(true);
    setError(null);
    setResult(null);
    try {
      const installResult = await installOpencode();
      setResult(installResult);
      onEnvironment(installResult.environment);
      if (!installResult.ok) {
        setError(installResult.error ?? t("env.failed"));
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setInstalling(false);
    }
  }

  async function refresh() {
    setInstalling(true);
    setError(null);
    try {
      onEnvironment(await bootstrapEnvironment(null));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setInstalling(false);
    }
  }

  const installed = Boolean(env.opencode);

  return (
    <section className="panel env-panel">
      <div className="panel-head">
        <h2>{t("env.title")}</h2>
        <Badge tone={installed ? (env.configExists ? "ok" : "warn") : "warn"}>
          {installed
            ? env.configExists
              ? t("env.ready")
              : t("env.configMissingBadge")
            : t("env.notInstalled")}
        </Badge>
      </div>

      <div className="env-grid">
        <div>
          <span>{t("env.os")}</span>
          <strong>
            {env.osLabel} · {env.arch}
          </strong>
        </div>
        <div>
          <span>{t("env.shell")}</span>
          <strong className="mono">{env.shell ?? "—"}</strong>
        </div>
        <div>
          <span>{t("env.opencode")}</span>
          <strong className="mono">
            {env.opencode
              ? `${env.opencode.version ?? "?"} · ${env.opencode.path}`
              : t("env.missing")}
          </strong>
        </div>
        <div>
          <span>{t("env.config")}</span>
          <strong className="mono" title={env.configPath}>
            {shortPath(env.configPath)} · {env.configFlavor.toUpperCase()}
          </strong>
        </div>
      </div>

      {!installed ? (
        <>
          <p className="hint">{t("env.installHint")}</p>
          <pre className="env-command">{env.installCommand}</pre>
          <div className="row-actions">
            <button
              type="button"
              className="btn primary"
              onClick={() => void install()}
              disabled={installing}
            >
              {installing ? t("env.installing") : t("env.install")}
            </button>
            <button
              type="button"
              className="btn"
              onClick={() => void refresh()}
              disabled={installing}
            >
              {t("env.refresh")}
            </button>
          </div>
        </>
      ) : !env.configExists ? (
        <>
          <p className="hint">{t("env.configMissing")}</p>
          <button
            type="button"
            className="btn primary"
            onClick={() => void refresh()}
            disabled={installing}
          >
            {installing ? t("misc.loading") : t("env.createConfig")}
          </button>
        </>
      ) : (
        <p className="hint">{t("env.readyHint")}</p>
      )}

      {env.configCreated ? (
        <div className="note-ok">{t("env.created")}</div>
      ) : null}
      {env.configFlavor === "v1" ? (
        <p className="hint">{t("env.v1Hint")}</p>
      ) : null}
      {env.os === "windows" ? (
        <p className="hint">{t("env.windowsHint")}</p>
      ) : null}

      {result?.output ? (
        <>
          <h3 className="subhead">{t("env.output")}</h3>
          <pre className="env-output">{result.output}</pre>
        </>
      ) : null}

    </section>
  );
}
