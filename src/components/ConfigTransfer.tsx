import { useId, useMemo, useState, type FormEvent } from "react";
import {
  applyConfigImport,
  confirmAction,
  exportConfigRedacted,
  pickConfigFile,
  pickSavePath,
  previewConfigImport,
} from "../api";
import { shortPath } from "../format";
import { useToastMessage } from "./Toast";
import type {
  ConfigImportAssessment,
  ConfigImportPreview,
  ConfigSummary,
} from "../types";
import { Badge } from "./Badge";

export function ConfigTransfer({
  configs,
  t,
  onApplied,
}: {
  configs: ConfigSummary[];
  t: (key: string) => string;
  onApplied: () => void;
}) {
  const exportFormId = useId();
  const importFormId = useId();
  const targets = useMemo(
    () => configs.filter((config) => config.file.exists),
    [configs],
  );
  const [exportSource, setExportSource] = useState(targets[0]?.file.path ?? "");
  const [importTarget, setImportTarget] = useState(targets[0]?.file.path ?? "");
  const [importSource, setImportSource] = useState("");
  const [preview, setPreview] = useState<ConfigImportPreview | null>(null);
  const [assessment, setAssessment] = useState<ConfigImportAssessment | null>(null);
  const [busy, setBusy] = useState<"export" | "pick" | "preview" | "import" | null>(
    null,
  );
  const setStatus = useToastMessage("ok");
  const setError = useToastMessage("danger");

  async function exportConfig(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!exportSource) return;
    setBusy("export");
    try {
      const configName = exportSource.split(/[\\/]/).pop() || "opencode.jsonc";
      const outputPath = await pickSavePath(
        configName.replace(/\.jsonc?$/i, ".redacted.jsonc"),
      );
      if (!outputPath) return;
      const result = await exportConfigRedacted(exportSource, outputPath);
      setStatus(
        `${t("transfer.exportDone")} · ${shortPath(result.outputPath)} · ${result.redactedSecrets} ${t("transfer.redactedCount")}`,
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  }

  async function chooseImportFile() {
    setBusy("pick");
    try {
      const path = await pickConfigFile();
      if (!path) return;
      setImportSource(path);
      setPreview(null);
      setAssessment(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  }

  async function inspectImport(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!importSource || !importTarget) return;
    setBusy("preview");
    setPreview(null);
    setAssessment(null);
    try {
      const result = await previewConfigImport(importSource, importTarget);
      setAssessment(result);
      setPreview(result.preview);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  }

  async function importConfig() {
    if (!preview) return;
    const confirmed = await confirmAction(
      `${t("transfer.confirmReplace")}\n${shortPath(preview.targetPath)}\n${t("transfer.snapshotBeforeReplace")}`,
      t("transfer.importTitle"),
    );
    if (!confirmed) return;
    setBusy("import");
    try {
      const result = await applyConfigImport(preview);
      setStatus(
        `${t("transfer.importDone")} · ${shortPath(result.targetPath)} · ${result.snapshotId}`,
      );
      setPreview(null);
      setAssessment(null);
      setImportSource("");
      onApplied();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
      setPreview(null);
    } finally {
      setBusy(null);
    }
  }

  return (
    <section className="panel stack">
      <div className="panel-head">
        <h2>{t("transfer.title")}</h2>
      </div>
      <p className="hint">{t("transfer.intro")}</p>

      <div className="transfer-grid">
        <form
          className="transfer-card"
          id={exportFormId}
          onSubmit={(event) => void exportConfig(event)}
          aria-labelledby={`${exportFormId}-heading`}
        >
          <h3 id={`${exportFormId}-heading`}>{t("transfer.exportTitle")}</h3>
          <p className="muted">{t("transfer.exportHint")}</p>
          <label className="field field-wide">
            <span>{t("transfer.sourceConfig")}</span>
            <select
              name="exportSource"
              value={exportSource}
              onChange={(event) => setExportSource(event.target.value)}
              required
            >
              {targets.map((config) => (
                <option value={config.file.path} key={config.file.path}>
                  [{t(`scope.${config.file.scope}`)}]{" "}
                  {shortPath(config.file.path)} ·{" "}
                  {config.schemaVersion.toUpperCase()}
                </option>
              ))}
            </select>
          </label>
          <button
            className="btn primary"
            type="submit"
            disabled={!exportSource || busy !== null}
          >
            {busy === "export"
              ? t("misc.loading")
              : t("transfer.exportRedacted")}
          </button>
        </form>

        <form
          className="transfer-card"
          id={importFormId}
          onSubmit={(event) => void inspectImport(event)}
          aria-labelledby={`${importFormId}-heading`}
        >
          <h3 id={`${importFormId}-heading`}>{t("transfer.importTitle")}</h3>
          <p className="muted">{t("transfer.importHint")}</p>
          <label className="field field-wide">
            <span>{t("transfer.importFile")}</span>
            <span className="transfer-file-row">
              <input
                name="importSource"
                value={importSource ? shortPath(importSource) : ""}
                placeholder={t("transfer.chooseFileHint")}
                readOnly
                aria-describedby={`${importFormId}-file-hint`}
              />
              <button
                className="btn"
                type="button"
                onClick={() => void chooseImportFile()}
                disabled={busy !== null}
              >
                {t("transfer.chooseFile")}
              </button>
            </span>
            <span className="hint" id={`${importFormId}-file-hint`}>
              {t("transfer.acceptedFiles")}
            </span>
          </label>
          <label className="field field-wide">
            <span>{t("transfer.targetConfig")}</span>
            <select
              name="importTarget"
              value={importTarget}
              onChange={(event) => {
                setImportTarget(event.target.value);
                setPreview(null);
                setAssessment(null);
              }}
              required
            >
              {targets.map((config) => (
                <option value={config.file.path} key={config.file.path}>
                  [{t(`scope.${config.file.scope}`)}]{" "}
                  {shortPath(config.file.path)} ·{" "}
                  {config.schemaVersion.toUpperCase()}
                </option>
              ))}
            </select>
          </label>
          <button
            className="btn"
            type="submit"
            disabled={!importSource || !importTarget || busy !== null}
          >
            {busy === "preview"
              ? t("misc.loading")
              : t("transfer.previewImport")}
          </button>

          {preview ? (
            <div className="transfer-preview" aria-live="polite">
              <div className="panel-head">
                <strong>{t("transfer.previewTitle")}</strong>
                <Badge
                  tone={
                    preview.hasInlineSecrets ||
                    preview.sourceVersion !== preview.targetVersion
                      ? "warn"
                      : "ok"
                  }
                >
                  {preview.sourceVersion.toUpperCase()}
                </Badge>
              </div>
              <div className="transfer-stats">
                <span>
                  {preview.providerCount} {t("stat.providers")}
                </span>
                <span>
                  {preview.modelCount} {t("stat.models")}
                </span>
                <span>{preview.sourceBytes.toLocaleString()} B</span>
              </div>
              <p className="mono muted" title={preview.sourcePath}>
                {shortPath(preview.sourcePath)} →{" "}
                {shortPath(preview.targetPath)}
              </p>
              {preview.warnings.map((warning) => (
                <p className="transfer-warning" key={warning}>
                  {warning}
                </p>
              ))}
              <button
                className="btn danger"
                type="button"
                onClick={() => void importConfig()}
                disabled={
                  busy !== null ||
                  preview.hasInlineSecrets ||
                  preview.sourceVersion !== preview.targetVersion ||
                  (assessment?.schemaReport.source !== "none" &&
                    assessment?.schemaReport.ok === false)
                }
              >
                {busy === "import"
                  ? t("misc.loading")
                  : t("transfer.replaceTarget")}
              </button>
              {assessment?.schemaReport.source !== "none" ? (
                <p
                  className={
                    assessment?.schemaReport.ok
                      ? "transfer-schema-ok"
                      : "transfer-warning"
                  }
                >
                  {assessment?.schemaReport.ok
                    ? t("transfer.schemaValid")
                    : `${t("transfer.schemaInvalid")} ${
                        assessment?.schemaReport.errors
                          .slice(0, 3)
                          .map((issue) => issue.message)
                          .join("；") ?? ""
                      }`}
                </p>
              ) : (
                <p className="muted">{t("transfer.schemaUnavailable")}</p>
              )}
            </div>
          ) : null}
        </form>
      </div>

    </section>
  );
}
