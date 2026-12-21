import type { ProbeResult } from "./types";

/** Human-readable probe failure, with actionable hints for auth errors instead
 * of a raw upstream dump (e.g. Agnes answers 401 "Invalid token"). */
export function probeFailure(
  result: ProbeResult,
  t: (k: string) => string,
): string {
  const raw = (result.error ?? result.message ?? "").trim();
  if (
    result.status === 401 ||
    /invalid token|unauthorized|invalid api key|incorrect api key/i.test(raw)
  ) {
    return t("probe.badKey");
  }
  if (result.status === 403) {
    return t("probe.forbidden");
  }
  if (result.status === 404) {
    return t("probe.notFound");
  }
  if (result.status === 429) {
    return t("probe.rateLimited");
  }
  return raw || (result.status ? `HTTP ${result.status}` : t("probe.failed"));
}
