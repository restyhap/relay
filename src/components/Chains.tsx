import { useCallback, useEffect, useMemo, useState } from "react";
import {
  activateChain,
  applyChainWrite,
  confirmAction,
  deleteChain,
  gatewayStatus,
  getChains,
  getScores,
  getSnapshots,
  refreshCatalog,
  restoreSnapshot,
  saveChain,
  startGateway,
  stopGateway,
} from "../api";
import { formatTime, shortPath } from "../format";
import type {
  Chain,
  ChainStore,
  ConfigSummary,
  GatewayStatus,
  ScoredModel,
  SnapshotMeta,
} from "../types";
import { Badge } from "./Badge";
import { Modal } from "./Modal";
import { useToastMessage } from "./Toast";

/** Proxy-chain workbench: build ordered provider/model chains; saving a chain
 * writes the generated `relay` provider straight into the OpenCode config. */
export function Chains({
  configs,
  projectDir,
  t,
  onApplied,
}: {
  configs: ConfigSummary[];
  projectDir: string | null;
  t: (k: string) => string;
  onApplied: () => void;
}) {
  const [store, setStore] = useState<ChainStore | null>(null);
  const [draft, setDraft] = useState<Chain | null>(null);
  const [scores, setScores] = useState<ScoredModel[]>([]);
  const [gateway, setGateway] = useState<GatewayStatus | null>(null);
  const [target, setTarget] = useState("");
  const [snapshots, setSnapshots] = useState<SnapshotMeta[]>([]);
  const [busy, setBusy] = useState<string | null>(null);
  const setError = useToastMessage("danger");
  const setNote = useToastMessage("ok");
  const [pickProvider, setPickProvider] = useState("");
  const [pickModel, setPickModel] = useState("");
  const [quickKey, setQuickKey] = useState("");
  const [addOpen, setAddOpen] = useState(false);
  const setAddError = useToastMessage("danger");
  const [newOpen, setNewOpen] = useState(false);
  const [newName, setNewName] = useState("");
  const [newDescription, setNewDescription] = useState("");
  const setNewError = useToastMessage("danger");

  const targets = useMemo(
    () => configs.filter((config) => config.file.exists && config.providers.length > 0),
    [configs],
  );

  const providers = useMemo(() => {
    const map = new Map<string, ConfigSummary["providers"][number]>();
    for (const config of targets) {
      for (const provider of config.providers) {
        if (!map.has(provider.id)) map.set(provider.id, provider);
      }
    }
    return [...map.values()];
  }, [targets]);

  /** Providers usable inside a chain (relay itself is excluded — no nesting). */
  const chainProviders = useMemo(
    () => providers.filter((item) => item.id !== "relay"),
    [providers],
  );

  /** Why a provider cannot be used in a proxy chain (if it cannot). */
  function providerBlockedReason(id: string): string | null {
    if (id === "opencode") return t("chains.clientOnly");
    if (enabledModels(id).length === 0) return t("chains.noEnabledModels");
    return null;
  }

  /** Only models that are enabled (not `disabled: true`) can join a chain. */
  const enabledModels = useCallback(
    (providerId: string) =>
      (providers.find((item) => item.id === providerId)?.models ?? []).filter(
        (model) => !model.disabled,
      ),
    [providers],
  );

  const providerModels = useMemo(
    () => enabledModels(pickProvider),
    [enabledModels, pickProvider],
  );

  /** `provider/model` split on the FIRST slash only — upstream model ids may
   * themselves contain slashes (e.g. `nvidia/z-ai/glm-5.3-flash`). */
  function splitRef(key: string): { providerId: string; modelId: string } {
    const index = key.indexOf("/");
    if (index === -1) return { providerId: key, modelId: "" };
    return {
      providerId: key.slice(0, index),
      modelId: key.slice(index + 1),
    };
  }

  /** `enabled` | `disabled` | `missing` for one chain step. */
  function stepState(key: string): "enabled" | "disabled" | "missing" {
    const { providerId, modelId } = splitRef(key);
    // Nested relay chains would loop through the gateway itself; Console
    // models only work inside the OpenCode client.
    if (providerId === "relay" || providerId === "opencode") return "disabled";
    const model = providers
      .find((item) => item.id === providerId)
      ?.models.find((item) => item.id === modelId);
    if (!model) return "missing";
    return model.disabled ? "disabled" : "enabled";
  }

  function invalidSteps(chain: Chain): string[] {
    return chain.steps.filter((step) => stepState(step) !== "enabled");
  }

  const recommended = useMemo(
    () =>
      [...scores]
        .filter(
          (model) =>
            model.score.selectable &&
            model.provider !== "relay" &&
            model.provider !== "opencode",
        )
        .sort((a, b) => (b.score.total ?? -1) - (a.score.total ?? -1))
        .slice(0, 60),
    [scores],
  );

  const load = useCallback(async () => {
    try {
      await refreshCatalog(projectDir);
      const [nextStore, nextScores, nextGateway] = await Promise.all([
        getChains(),
        getScores(),
        gatewayStatus().catch(() => null),
      ]);
      setStore(nextStore);
      setScores(nextScores);
      setGateway(nextGateway);
      setDraft((current) => {
        if (current && nextStore.chains.some((chain) => chain.id === current.id)) {
          return nextStore.chains.find((chain) => chain.id === current.id) ?? current;
        }
        const active =
          nextStore.chains.find((chain) => chain.id === nextStore.active) ??
          nextStore.chains[0] ??
          null;
        return active ? { ...active } : null;
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }, [projectDir]);

  useEffect(() => {
    void load();
  }, [load]);

  useEffect(() => {
    if (!target && targets[0]) setTarget(targets[0].file.path);
  }, [target, targets]);

  useEffect(() => {
    if (!target) return;
    void getSnapshots(target).then(setSnapshots).catch(() => setSnapshots([]));
  }, [target]);

  function selectChain(chain: Chain) {
    setDraft({ ...chain, steps: [...chain.steps] });
  }

  function openNewChain() {
    setNewName("");
    setNewDescription("");
    setNewError(null);
    setNewOpen(true);
  }

  /** Create the chain (chains.json only — the config is written later when a
   * model is saved into a chain). */
  async function createChain() {
    if (!newName.trim()) {
      setNewError(t("chains.nameRequired"));
      return;
    }
    setBusy("new");
    setNewError(null);
    try {
      const chain: Chain = {
        id: `custom-${Date.now()}`,
        name: newName.trim(),
        description: newDescription.trim() || null,
        steps: [],
        preset: false,
        updatedAt: null,
      };
      const store = await saveChain(chain);
      setStore(store);
      const saved = store.chains.find((item) => item.id === chain.id) ?? chain;
      setDraft({ ...saved, steps: [...saved.steps] });
      setNewOpen(false);
      setNote(t("chains.created"));
    } catch (err) {
      setNewError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  }

  function update(patch: Partial<Chain>) {
    setDraft((current) => (current ? { ...current, ...patch } : current));
  }

  function openAddModel() {
    setAddError(null);
    setQuickKey("");
    setPickProvider("");
    setPickModel("");
    setAddOpen(true);
  }

  function closeAddModel() {
    setAddOpen(false);
    setAddError(null);
  }

  /** Confirm the modal selection: append the model, save the chain and write
   * the config immediately, then close the modal. */
  async function confirmAddModel() {
    if (!draft) return;
    if (!pickProvider || !pickModel) {
      setAddError(t("chains.pickModelFirst"));
      return;
    }
    const key = `${pickProvider}/${pickModel}`;
    if (draft.steps.includes(key)) {
      setAddError(t("chains.duplicateStep"));
      return;
    }
    if (stepState(key) !== "enabled") {
      setAddError(t("chains.modelDisabled"));
      return;
    }
    const next: Chain = { ...draft, steps: [...draft.steps, key] };
    setAddError(null);
    setBusy("save");
    try {
      const store = await saveChainOnly(next);
      if (!store) {
        setAddError(t("chains.saveFailed"));
        return;
      }
      await writeConfig(store.active);
      closeAddModel();
    } catch (err) {
      setAddError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  }

  function removeStep(index: number) {
    if (!draft) return;
    const steps = draft.steps.filter((_, i) => i !== index);
    update({ steps });
    autosave({ ...draft, steps });
  }

  function moveStep(index: number, delta: number) {
    if (!draft) return;
    const next = [...draft.steps];
    const targetIndex = index + delta;
    if (targetIndex < 0 || targetIndex >= next.length) return;
    [next[index], next[targetIndex]] = [next[targetIndex], next[index]];
    update({ steps: next });
    autosave({ ...draft, steps: next });
  }

  function replaceStep(index: number, key: string) {
    if (!draft || !key) return;
    if (stepState(key) !== "enabled") {
      setError(t("chains.modelDisabled"));
      return;
    }
    const next = [...draft.steps];
    next[index] = key;
    update({ steps: next });
    autosave({ ...draft, steps: next });
  }

  /** Write every chain into the config as the `relay` provider and point the
   * top-level model at the current default chain. */
  async function writeConfig(chainId: string): Promise<boolean> {
    if (!target) {
      setError(t("chains.pickTargetFirst"));
      return false;
    }
    const result = await applyChainWrite(target, chainId, "");
    if (result.changed) {
      setNote(`${t("chains.written")} · ${result.snapshotId || "-"}`);
      setSnapshots(await getSnapshots(target));
      onApplied();
    } else {
      setNote(t("chains.writtenNoChange"));
    }
    setGateway(await gatewayStatus().catch(() => null));
    return true;
  }

  /** Persist a chain to chains.json (no config write) and refresh the store. */
  async function saveChainOnly(chain: Chain): Promise<ChainStore | null> {
    try {
      const store = await saveChain(chain);
      setStore(store);
      const saved = store.chains.find((item) => item.id === chain.id);
      if (saved) setDraft({ ...saved, steps: [...saved.steps] });
      return store;
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
      return null;
    }
  }

  /** Silent autosave for structural edits (remove / reorder / rename). */
  function autosave(next: Chain) {
    void saveChainOnly(next).catch(() => undefined);
  }

  async function makeActive() {
    if (!draft) return;
    setBusy("active");
    try {
      const store = await saveChainOnly(draft);
      if (!store) return;
      const next = await activateChain(draft.id);
      setStore(next);
      await writeConfig(draft.id);
      setNote(t("chains.activated"));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  }

  async function destroy() {
    if (!draft || !(await confirmAction(t("chains.confirmDelete")))) return;
    setBusy("delete");
    try {
      const next = await deleteChain(draft.id);
      setStore(next);
      const first = next.chains[0];
      setDraft(first ? { ...first, steps: [...first.steps] } : null);
      await writeConfig(next.active);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  }

  async function toggleGateway() {
    setBusy("gateway");
    try {
      if (gateway?.running) {
        await stopGateway();
        setGateway(null);
      } else {
        setGateway(await startGateway(projectDir));
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  }

  async function restore(id: string) {
    if (!(await confirmAction(t("chains.confirmRestore")))) return;
    setBusy("restore");
    try {
      const path = await restoreSnapshot(id);
      setNote(`${t("chains.restored")} · ${shortPath(path)}`);
      setSnapshots(await getSnapshots(target));
      onApplied();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(null);
    }
  }

  return (
    <div className="stack">
      <div className="toolbar">
        <select
          className="select"
          value={target}
          onChange={(event) => setTarget(event.target.value)}
        >
          {targets.map((config) => (
            <option value={config.file.path} key={config.file.path}>
              {shortPath(config.file.path)}
            </option>
          ))}
        </select>
        <Badge tone={gateway?.running ? "ok" : "muted"}>
          {gateway?.running
            ? `${t("chains.gatewayOn")} :${gateway.port}`
            : t("chains.gatewayOff")}
        </Badge>
        <button
          type="button"
          className="btn small"
          onClick={() => void toggleGateway()}
          disabled={busy !== null}
        >
          {gateway?.running ? t("chains.stopGateway") : t("chains.startGateway")}
        </button>
        <span className="spacer" />
        <span className="muted">{t("chains.autoWriteHint")}</span>
      </div>

      {!gateway?.running ? (
        <div className="inline-error">{t("chains.gatewayBanner")}</div>
      ) : null}

      <div className="chain-layout">
        <section className="panel chain-list">
          <div className="panel-head">
            <h2>{t("chains.listTitle")}</h2>
            <button type="button" className="btn small" onClick={openNewChain}>
              {t("chains.new")}
            </button>
          </div>
          <div className="chain-cards">
            {(store?.chains ?? []).map((chain) => (
              <button
                key={chain.id}
                type="button"
                className={`chain-card ${draft?.id === chain.id ? "active" : ""}`}
                onClick={() => selectChain(chain)}
              >
                <span className="chain-card-name">
                  {chain.name}
                  {chain.preset ? <Badge tone="muted">{t("chains.preset")}</Badge> : null}
                  {store?.active === chain.id ? (
                    <Badge tone="ok">{t("chains.active")}</Badge>
                  ) : null}
                </span>
                <span className="chain-card-meta">
                  {chain.steps.length} {t("chains.steps")}
                  {invalidSteps(chain).length > 0 ? (
                    <Badge tone="danger">
                      {invalidSteps(chain).length} {t("chains.brokenSteps")}
                    </Badge>
                  ) : null}
                </span>
              </button>
            ))}
          </div>
        </section>

        {draft ? (
          <section className="panel chain-editor">
            <div className="panel-head">
              <h2>{t("chains.editTitle")}</h2>
              <div className="row-actions">
                <button
                  type="button"
                  className="btn small"
                  onClick={() => void makeActive()}
                  disabled={busy !== null}
                >
                  {t("chains.makeActive")}
                </button>
                <button
                  type="button"
                  className="btn small danger"
                  onClick={() => void destroy()}
                  disabled={busy !== null}
                >
                  {t("chains.delete")}
                </button>
              </div>
            </div>

            <p className="hint">{t("chains.saveHint2")}</p>

            <div className="field-row">
              <label className="field">
                <span>{t("chains.name")}</span>
                <input
                  value={draft.name}
                  onChange={(event) => update({ name: event.target.value })}
                  onBlur={() => {
                    const name = draft.name.trim();
                    if (!name || name === draft.name) return;
                    autosave({ ...draft, name });
                  }}
                  spellCheck={false}
                />
              </label>
              <label className="field field-wide">
                <span>{t("chains.description")}</span>
                <input
                  value={draft.description ?? ""}
                  onChange={(event) =>
                    update({ description: event.target.value || null })
                  }
                  onBlur={() =>
                    autosave({
                      ...draft,
                      description: (draft.description ?? "").trim() || null,
                    })
                  }
                  placeholder={t("chains.descriptionHint")}
                  spellCheck={false}
                />
              </label>
            </div>

            <h3 className="subhead">{t("chains.stepsTitle")}</h3>
            <p className="hint">{t("chains.stepsHint")}</p>
            <p className="hint">{t("chains.chainProvidersHint")}</p>

            <div className="chain-steps">
              {draft.steps.length === 0 ? (
                <div className="muted pad">{t("chains.stepsEmpty")}</div>
              ) : (
                draft.steps.map((key, index) => {
                  const { providerId, modelId } = splitRef(key);
                  return (
                    <div className="chain-step" key={`${key}-${index}`}>
                      <span className="chain-step-index">{index + 1}</span>
                      <select
                        className="select"
                        value={providerId}
                        onChange={(event) => {
                          const nextProvider =
                            chainProviders.find(
                              (item) => item.id === event.target.value,
                            ) ?? null;
                          const first = nextProvider?.models.find(
                            (model) => !model.disabled,
                          )?.id;
                          if (!first) {
                            setError(t("chains.noEnabledModels"));
                            return;
                          }
                          replaceStep(index, `${event.target.value}/${first}`);
                        }}
                      >
                        {!chainProviders.some((item) => item.id === providerId) ? (
                          <option value={providerId}>
                            {providerId} · {t("chains.stepDisabled")}
                          </option>
                        ) : null}
                        {chainProviders.map((item) => {
                          const reason = providerBlockedReason(item.id);
                          return (
                            <option
                              value={item.id}
                              key={item.id}
                              disabled={reason !== null}
                            >
                              {item.id}
                              {reason ? ` · ${reason}` : ""}
                            </option>
                          );
                        })}
                      </select>
                      <select
                        className={`select ${
                          stepState(key) !== "enabled" ? "select-invalid" : ""
                        }`}
                        value={modelId ?? ""}
                        title={
                          stepState(key) === "enabled"
                            ? undefined
                            : t("chains.stepDisabled")
                        }
                        onChange={(event) =>
                          replaceStep(index, `${providerId}/${event.target.value}`)
                        }
                      >
                        {stepState(key) !== "enabled" ? (
                          <option value={modelId ?? ""}>
                            {modelId} · {t("chains.stepDisabled")}
                          </option>
                        ) : null}
                        {enabledModels(providerId).map((model) => (
                          <option value={model.id} key={model.id}>
                            {model.id}
                          </option>
                        ))}
                      </select>
                      <div className="chain-step-actions">
                        <button
                          type="button"
                          className="btn tiny"
                          onClick={() => moveStep(index, -1)}
                          disabled={index === 0}
                          title={t("chains.moveUp")}
                        >
                          ↑
                        </button>
                        <button
                          type="button"
                          className="btn tiny"
                          onClick={() => moveStep(index, 1)}
                          disabled={index === draft.steps.length - 1}
                          title={t("chains.moveDown")}
                        >
                          ↓
                        </button>
                        <button
                          type="button"
                          className="btn tiny danger"
                          onClick={() => removeStep(index)}
                          title={t("chains.removeStep")}
                        >
                          ✕
                        </button>
                      </div>
                    </div>
                  );
                })
              )}
            </div>

            <div className="subhead-row">
              <h3 className="subhead">{t("chains.addTitle")}</h3>
              <button
                type="button"
                className="btn small primary"
                onClick={openAddModel}
              >
                {t("chains.openAdd")}
              </button>
            </div>
          </section>
        ) : null}
      </div>

      <section className="panel">
        <div className="panel-head">
          <h2>{t("chains.snapshots")}</h2>
        </div>
        {snapshots.length === 0 ? (
          <div className="muted pad">{t("chains.noSnapshots")}</div>
        ) : (
          <div className="snapshot-list">
            {snapshots.slice(0, 8).map((snapshot) => (
              <div className="snapshot-row" key={snapshot.id}>
                <span className="muted">{formatTime(snapshot.createdAt * 1000)}</span>
                <span className="mono">{snapshot.reason}</span>
                <span className="muted">{shortPath(snapshot.path)}</span>
                <span className="spacer" />
                <button
                  type="button"
                  className="btn tiny"
                  onClick={() => void restore(snapshot.id)}
                  disabled={busy !== null}
                >
                  {t("chains.restore")}
                </button>
              </div>
            ))}
          </div>
        )}
      </section>

      {newOpen ? (
        <Modal
          title={t("chains.newChainTitle")}
          subtitle={t("chains.newChainHint")}
          onClose={() => setNewOpen(false)}
          footer={
            <>
              <button
                type="button"
                className="btn"
                onClick={() => setNewOpen(false)}
              >
                {t("action.cancel")}
              </button>
              <span className="spacer" />
              <button
                type="button"
                className="btn primary"
                onClick={() => void createChain()}
                disabled={busy !== null || !newName.trim()}
              >
                {busy === "new" ? t("misc.loading") : t("chains.create")}
              </button>
            </>
          }
        >
          <label className="field">
            <span>{t("chains.name")}</span>
            <input
              value={newName}
              onChange={(event) => setNewName(event.target.value)}
              placeholder={t("chains.newName")}
              spellCheck={false}
              autoFocus
            />
          </label>
          <label className="field">
            <span>{t("chains.description")}</span>
            <input
              value={newDescription}
              onChange={(event) => setNewDescription(event.target.value)}
              placeholder={t("chains.descriptionHint")}
              spellCheck={false}
            />
          </label>
        </Modal>
      ) : null}

      {addOpen ? (
        <Modal
          title={t("chains.addTitle")}
          subtitle={t("chains.addHint")}
          onClose={closeAddModel}
          footer={
            <>
              <button type="button" className="btn" onClick={closeAddModel}>
                {t("action.cancel")}
              </button>
              <span className="spacer" />
              <button
                type="button"
                className="btn primary"
                onClick={() => void confirmAddModel()}
                disabled={!pickProvider || !pickModel || busy !== null}
              >
                {busy === "save" ? t("misc.loading") : t("chains.saveAdd")}
              </button>
            </>
          }
        >
          <label className="field">
            <span>{t("chains.quickPick")}</span>
            <select
              className="select"
              value={quickKey}
              onChange={(event) => {
                const key = event.target.value;
                setQuickKey(key);
                setAddError(null);
                if (!key) return;
                const { providerId, modelId } = splitRef(key);
                setPickProvider(providerId);
                setPickModel(modelId);
              }}
            >
              <option value="">{t("chains.quickPickHint")}</option>
              {recommended.map((model) => (
                <option value={model.key} key={model.key}>
                  {(model.score.total ?? "—") + " · " + model.key}
                </option>
              ))}
            </select>
          </label>

          <div className="field-row">
            <label className="field">
              <span>{t("chains.provider")}</span>
              <select
                className="select"
                value={pickProvider}
                onChange={(event) => {
                  setQuickKey("");
                  setAddError(null);
                  setPickProvider(event.target.value);
                  setPickModel(
                    (chainProviders.find(
                      (item) => item.id === event.target.value,
                    )?.models ?? []).find((model) => !model.disabled)?.id ?? "",
                  );
                }}
              >
                <option value="">{t("chains.pickProvider")}</option>
                {chainProviders.map((item) => {
                  const reason = providerBlockedReason(item.id);
                  return (
                    <option
                      value={item.id}
                      key={item.id}
                      disabled={reason !== null}
                    >
                      {item.id}
                      {reason ? ` · ${reason}` : ""}
                    </option>
                  );
                })}
              </select>
            </label>
            <label className="field">
              <span>{t("chains.model")}</span>
              <select
                className="select"
                value={pickModel}
                onChange={(event) => {
                  setQuickKey("");
                  setAddError(null);
                  setPickModel(event.target.value);
                }}
              >
                <option value="">{t("chains.pickModel")}</option>
                {providerModels.map((model) => (
                  <option value={model.id} key={model.id}>
                    {model.id}
                  </option>
                ))}
              </select>
            </label>
          </div>

        </Modal>
      ) : null}
    </div>
  );
}
