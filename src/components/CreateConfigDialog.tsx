import { useEffect, useState } from "react";
import { createConfig, getOpencodeVersion } from "../api";
import { shortPath } from "../format";
import { Badge } from "./Badge";
import { Modal } from "./Modal";
import { useToastMessage } from "./Toast";

export function CreateConfigDialog({
  globalPath,
  projectDir,
  onClose,
  onCreated,
  t,
}: {
  globalPath: string;
  projectDir: string | null;
  onClose: () => void;
  onCreated: (path: string) => void;
  t: (k: string) => string;
}) {
  const projectPath = projectDir
    ? `${projectDir.replace(/\/+$/, "")}/opencode.jsonc`
    : null;
  const [scope, setScope] = useState<"global" | "project">("global");
  const [busy, setBusy] = useState(false);
  const setError = useToastMessage("danger");
  const [version, setVersion] = useState<string | null | undefined>(undefined);

  useEffect(() => {
    let alive = true;
    void getOpencodeVersion()
      .then((value) => {
        if (alive) setVersion(value);
      })
      .catch(() => {
        if (alive) setVersion(null);
      });
    return () => {
      alive = false;
    };
  }, []);

  const major = version ? Number(version.split(".")[0]) : 0;
  const schemaHint =
    version === undefined
      ? t("misc.loading")
      : version && major >= 2
        ? t("create.schemaV2")
        : version && major === 1
          ? t("create.schemaV1")
          : t("create.schemaUnknown");

  const target = scope === "global" ? globalPath : projectPath;

  async function create() {
    if (!target) return;
    setBusy(true);
    setError(null);
    try {
      const created = await createConfig(target);
      onCreated(created);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Modal
      title={t("create.title")}
      subtitle={t("create.subtitle")}
      onClose={onClose}
      footer={
        <>
          <button type="button" className="btn" onClick={onClose}>
            {t("action.cancel")}
          </button>
          <span className="spacer" />
          <button
            type="button"
            className="btn primary"
            onClick={() => void create()}
            disabled={busy || !target}
          >
            {busy ? t("misc.loading") : t("create.confirm")}
          </button>
        </>
      }
    >
      <div className="choice-grid">
        <button
          type="button"
          className={`choice-card ${scope === "global" ? "active" : ""}`}
          onClick={() => setScope("global")}
        >
          <span className="choice-title">{t("create.global")}</span>
          <span className="mono choice-path" title={globalPath}>
            {shortPath(globalPath)}
          </span>
          <span className="muted choice-desc">{t("create.globalDesc")}</span>
        </button>

        <button
          type="button"
          className={`choice-card ${scope === "project" ? "active" : ""} ${
            projectPath ? "" : "disabled"
          }`}
          onClick={() => projectPath && setScope("project")}
          disabled={!projectPath}
        >
          <span className="choice-title">{t("create.project")}</span>
          <span className="mono choice-path" title={projectPath ?? undefined}>
            {projectPath ? shortPath(projectPath) : "—"}
          </span>
          <span className="muted choice-desc">
            {projectPath ? t("create.projectDesc") : t("create.projectHint")}
          </span>
        </button>
      </div>

      <div className="create-version">
        <Badge tone={version ? "ok" : "muted"}>
          {version ? `OpenCode v${version}` : t("create.versionUnknown")}
        </Badge>
        <span className="muted">{schemaHint}</span>
      </div>

      <p className="hint">{t("create.note")}</p>
    </Modal>
  );
}
