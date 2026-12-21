import { type ConfigSummary } from "../types";
import { EvalPanel } from "./EvalPanel";

/**
 * 模型与评分 page.
 *
 * The old leaderboard (AA/SWE/TB/LCB/ECI weights, calibration anchors and the
 * keyword-matching "model test") is gone: it ranked models by benchmark
 * numbers pasted in by hand, not by what this machine's configured models can
 * actually do. Scoring now runs the bundled task bank against the selected
 * models and stores a traceable report per run.
 */
export function Models({
  configs,
  projectDir,
  t,
}: {
  configs: ConfigSummary[];
  projectDir: string | null;
  t: (k: string) => string;
}) {
  void projectDir;
  return (
    <div className="stack">
      <p className="hint">{t("models.subtitle")}</p>
      <EvalPanel configs={configs} t={t} />
    </div>
  );
}
