import type { ProbeResult } from "../types";
import { Badge } from "./Badge";

export function ProbeView({
  result,
  loading,
  t,
}: {
  result: ProbeResult | null;
  loading: boolean;
  t: (k: string) => string;
}) {
  if (loading) {
    return (
      <div className="probe probe-loading">
        <span className="spinner" aria-hidden />
        {t("probe.running")}
      </div>
    );
  }
  if (!result) return null;

  return (
    <div className={`probe ${result.ok ? "probe-ok" : "probe-fail"}`}>
      <div className="probe-head">
        <Badge tone={result.ok ? "ok" : "danger"}>
          {result.ok ? t("probe.ok") : t("probe.failed")}
        </Badge>
        <span className="mono">{result.status ?? "—"}</span>
        <span>{result.latencyMs} ms</span>
        {result.modelCount != null ? (
          <span>
            {result.modelCount} {t("stat.models")}
          </span>
        ) : null}
        <span className="mono muted">{result.authSource}</span>
      </div>
      {result.endpoint ? (
        <div className="mono probe-endpoint" title={result.endpoint}>
          {result.endpoint}
        </div>
      ) : null}
      {result.message ? <div className="probe-msg">{result.message}</div> : null}
      {result.error ? (
        <div className="probe-err mono">{result.error}</div>
      ) : null}
      {result.sample.length > 0 ? (
        <div className="chips">
          {result.sample.map((id) => (
            <span className="chip mono" key={id}>
              {id}
            </span>
          ))}
        </div>
      ) : null}
    </div>
  );
}
