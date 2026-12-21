import { useEffect, useMemo, useState } from "react";
import { readConfigSections, writeConfigSection } from "../api";
import { shortPath } from "../format";
import type { ConfigSummary } from "../types";
import { useToastMessage } from "./Toast";

export type SectionKind =
  | "agents"
  | "skills"
  | "mcp"
  | "plugins"
  | "advanced";

const ADVANCED_COMMON = [
  "model",
  "small_model",
  "default_agent",
  "share",
  "autoshare",
  "instructions",
  "formatter",
  "watcher",
  "compaction",
  "policies",
  "experimental",
  "disabled_providers",
  "enabled_providers",
  "username",
  "shell",
  "tools",
  "tool_output",
  "worktree",
  "warming",
];

const ADVANCED_V1 = [
  "autoupdate",
  "permission",
  "snapshot",
  "attachment",
  "reference",
  "command",
];

const ADVANCED_V2 = [
  "update",
  "permissions",
  "snapshots",
  "media",
  "references",
  "commands",
];

function keysFor(kind: SectionKind, v1: boolean): string[] {
  switch (kind) {
    case "agents":
      return [v1 ? "agent" : "agents"];
    case "plugins":
      return [v1 ? "plugin" : "plugins"];
    case "skills":
      return ["skills"];
    case "mcp":
      return ["mcp"];
    case "advanced":
      return [...ADVANCED_COMMON, ...(v1 ? ADVANCED_V1 : ADVANCED_V2)];
  }
}

function defaultFor(kind: SectionKind, v1: boolean): unknown {
  if (kind === "skills") {
    return v1 ? { paths: [], urls: [] } : [];
  }
  if (kind === "plugins") return [];
  if (kind === "mcp" && !v1) return { servers: {} };
  if (kind === "advanced") return {};
  return {};
}

export function Sections({
  kind,
  configs,
  t,
  onApplied,
}: {
  kind: SectionKind;
  configs: ConfigSummary[];
  t: (k: string) => string;
  onApplied: () => void;
}) {
  const targets = useMemo(
    () => configs.filter((config) => config.file.exists),
    [configs],
  );
  const [target, setTarget] = useState(targets[0]?.file.path ?? "");
  const [text, setText] = useState("{}");
  const [savedKeys, setSavedKeys] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const setNote = useToastMessage("ok");
  const setError = useToastMessage("danger");

  const config = targets.find((item) => item.file.path === target);
  const v1 = config?.schemaVersion === "v1";
  const keys = keysFor(kind, v1);

  useEffect(() => {
    if (!target && targets[0]) setTarget(targets[0].file.path);
  }, [target, targets]);

  async function load() {
    if (!target) return;
    try {
      const value = await readConfigSections(target, keys);
      if (kind === "advanced") {
        setSavedKeys(Object.keys(value));
        setText(JSON.stringify(value ?? {}, null, 2));
      } else {
        const key = keys[0];
        const current = value[key];
        setSavedKeys(current === undefined ? [] : [key]);
        setText(
          JSON.stringify(
            current === undefined ? defaultFor(kind, v1) : current,
            null,
            2,
          ),
        );
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  useEffect(() => {
    if (target) void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [target, kind]);

  async function save() {
    if (!target) return;
    setBusy(true);
    try {
      const parsed = JSON.parse(text) as unknown;
      if (kind === "advanced") {
        if (
          !parsed ||
          typeof parsed !== "object" ||
          Array.isArray(parsed)
        ) {
          throw new Error(t("sections.needObject"));
        }
        const object = parsed as Record<string, unknown>;
        const nextKeys = Object.keys(object);
        const removed = savedKeys.filter((key) => !nextKeys.includes(key));
        for (const key of nextKeys) {
          await writeConfigSection(target, key, object[key]);
        }
        for (const key of removed) {
          await writeConfigSection(target, key, null);
        }
      } else {
        if (kind === "plugins" && !Array.isArray(parsed)) {
          throw new Error(t("sections.needArray"));
        }
        if (
          (kind === "agents" || kind === "mcp") &&
          (!parsed || typeof parsed !== "object" || Array.isArray(parsed))
        ) {
          throw new Error(t("sections.needObject"));
        }
        if (kind === "skills") {
          if (v1 && (!parsed || typeof parsed !== "object" || Array.isArray(parsed))) {
            throw new Error(t("sections.needObject"));
          }
          if (!v1 && !Array.isArray(parsed)) {
            throw new Error(t("sections.needArray"));
          }
        }
        await writeConfigSection(target, keys[0], parsed);
      }
      setNote(t("sections.saved"));
      await load();
      onApplied();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="stack">
      <section className="panel">
        <div className="panel-head">
          <h2>{t(`sections.${kind}.title`)}</h2>
          <span className="muted mono">
            {config ? config.schemaVersion.toUpperCase() : "—"}
          </span>
        </div>
        <p className="hint">{t(`sections.${kind}.hint`)}</p>

        {targets.length === 0 ? (
          <div className="muted pad">{t("sections.noConfig")}</div>
        ) : (
          <>
            <label className="field field-wide">
              <span>{t("policy.target")}</span>
              <select
                value={target}
                onChange={(event) => setTarget(event.target.value)}
              >
                {targets.map((item) => (
                  <option value={item.file.path} key={item.file.path}>
                    [{t(`scope.${item.file.scope}`)}]{" "}
                    {shortPath(item.file.path)}
                  </option>
                ))}
              </select>
            </label>

            <label className="field field-wide">
              <span className="mono">
                {kind === "advanced" ? "opencode.jsonc" : keys.join(", ")}
              </span>
              <textarea
                className="code-area"
                value={text}
                onChange={(event) => setText(event.target.value)}
                spellCheck={false}
              />
            </label>

            <div className="row-actions">
              <button
                type="button"
                className="btn primary"
                onClick={() => void save()}
                disabled={busy}
              >
                {busy ? t("misc.loading") : t("sections.save")}
              </button>
              <button
                type="button"
                className="btn"
                onClick={() => void load()}
                disabled={busy}
              >
                {t("sections.reload")}
              </button>
              <span className="muted">
                {t("sections.writeHint")}
              </span>
            </div>
          </>
        )}
      </section>
    </div>
  );
}
