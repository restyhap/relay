import { useEffect, useMemo, useState } from "react";
import type { ModelRetestCheck, ModelSummary } from "../types";
import { compactNumber, price } from "../format";
import { arrayMove } from "../reorder";
import { useDragRegistry } from "../dragRegistry";
import { Badge } from "./Badge";
import {
  DataTable,
  measureTextWidth,
  type DataTableColumn,
} from "./DataTable";

type SortKey = "context" | "output" | "costInput" | "costOutput";
type SortDirection = "asc" | "desc";

function isFree(model: ModelSummary) {
  return model.costInput === 0 && model.costOutput === 0;
}

function metered(value: number | null) {
  if (value == null) return "—";
  return value === 0 ? "0" : price(value);
}

export function ModelTable({
  models,
  t,
  limit = 10,
  selectable = false,
  selected,
  onToggle,
  onReorder,
  droppableId,
  reorderable = false,
  retestChecks,
  probingModelId,
  disablingModelId,
  onDisableModel,
  removingModelId,
  onRemoveModel,
}: {
  models: ModelSummary[];
  t: (k: string) => string;
  limit?: number;
  selectable?: boolean;
  selected?: Set<string>;
  onToggle?: (id: string) => void;
  /** Persisted on drop: receives every model id in the new order. */
  onReorder?: (orderedIds: string[]) => void;
  /** Unique droppable id for this provider's model list. */
  droppableId: string;
  /** Whether dragging is allowed (e.g. off while a "free only" filter is on). */
  reorderable?: boolean;
  /** Optional per-model real-use verification results, rendered inline in each row. */
  retestChecks?: Map<string, ModelRetestCheck>;
  probingModelId?: string | null;
  disablingModelId?: string | null;
  onDisableModel?: (modelId: string) => void;
  removingModelId?: string | null;
  onRemoveModel?: (modelId: string) => void;
}) {
  const [showAll, setShowAll] = useState(false);
  const [optimisticOrder, setOptimisticOrder] = useState<string[] | null>(null);
  const [sort, setSort] = useState<{
    key: SortKey;
    direction: SortDirection;
  } | null>(null);
  const registry = useDragRegistry();

  const canReorder =
    Boolean(onReorder) && reorderable && !sort && models.length > 1;

  const ordered = useMemo(() => {
    const list = [...models];
    if (!sort) {
      if (!canReorder) {
        return list.sort((a, b) => Number(isFree(b)) - Number(isFree(a)));
      }
      if (optimisticOrder) {
        const rank = new Map(optimisticOrder.map((id, index) => [id, index]));
        list.sort((a, b) => {
          const left = rank.get(a.id);
          const right = rank.get(b.id);
          if (left != null && right != null) return left - right;
          if (left != null) return -1;
          if (right != null) return 1;
          return 0;
        });
      }
      return list;
    }
    const freeRank = (model: ModelSummary) => Number(isFree(model));
    const direction = sort.direction === "asc" ? 1 : -1;
    return list.sort((a, b) => {
      const left = a[sort.key];
      const right = b[sort.key];
      if (left == null && right == null) {
        return freeRank(b) - freeRank(a) || a.id.localeCompare(b.id);
      }
      // Missing values always go last.
      if (left == null) return 1;
      if (right == null) return -1;
      if (left !== right) {
        return (left - right) * direction;
      }
      return freeRank(b) - freeRank(a) || a.id.localeCompare(b.id);
    });
  }, [models, sort, canReorder, optimisticOrder]);

  // Register this table's drop handler with the shared DragDropContext.
  useEffect(() => {
    if (!registry || !canReorder || !onReorder) return;
    return registry.register(droppableId, (result) => {
      if (!result.destination) return;
      if (result.destination.index === result.source.index) return;
      const ids = ordered.map((model) => model.id);
      const next = arrayMove(ids, result.source.index, result.destination.index);
      setOptimisticOrder(next);
      onReorder(next);
    });
  }, [registry, canReorder, droppableId, ordered, onReorder]);

  // Drop the optimistic order once the incoming models match it.
  useEffect(() => {
    if (!optimisticOrder) return;
    const ids = models.map((model) => model.id);
    if (
      ids.length === optimisticOrder.length &&
      ids.every((id, index) => id === optimisticOrder[index])
    ) {
      setOptimisticOrder(null);
    }
  }, [models, optimisticOrder]);

  const visible = showAll ? ordered : ordered.slice(0, limit);

  // The model column's minimum is the widest visible id (canvas-measured, so
  // it works in WebKit where intrinsic grid sizing is unreliable), with a hard
  // cap; the column also shares leftover width via its fr grow, so on wide
  // windows every column grows together instead of leaving a blank filler.
  const modelColPx = useMemo(() => {
    if (visible.length === 0) return 200;
    let text = "";
    for (const model of visible) {
      if (model.id.length > text.length) text = model.id;
    }
    const width = measureTextWidth(text);
    const hasFreeBadge = visible.some(isFree);
    // + gap, badge, cell paddings and the column separator padding. Keep the
    // column compact: the id truncates with a tooltip, the badge stays whole.
    const total = width + (hasFreeBadge ? 44 : 0) + 22;
    return Math.max(140, Math.round(Math.min(total, 380)));
  }, [visible]);

  function toggleSort(key: SortKey) {
    setSort((current) =>
      current?.key === key
        ? { key, direction: current.direction === "asc" ? "desc" : "asc" }
        : { key, direction: "asc" },
    );
  }

  function sortHeader(key: SortKey, label: string) {
    const active = sort?.key === key;
    return (
      <button
        type="button"
        className={`th-sort ${active ? "active" : ""}`}
        onClick={() => toggleSort(key)}
        aria-sort={
          active
            ? sort!.direction === "asc"
              ? "ascending"
              : "descending"
            : "none"
        }
      >
        <span>{label}</span>
        <span className="sort-arrow" aria-hidden>
          {active ? (sort!.direction === "asc" ? "↑" : "↓") : "↕"}
        </span>
      </button>
    );
  }

  const columns: DataTableColumn<ModelSummary>[] = [];
  if (selectable) {
    columns.push({
      key: "pick",
      header: "",
      min: 32,
      grow: 0,
      cellClassName: "pick",
      render: (model) => (
        <input
          type="checkbox"
          className="row-check"
          checked={selected?.has(model.id) ?? false}
          onChange={() => onToggle?.(model.id)}
          onClick={(event) => event.stopPropagation()}
          aria-label={model.id}
        />
      ),
    });
  }
  columns.push({
    key: "model",
    header: t("table.model"),
    // Min = the content-hug width of the widest visible id (+ badge); the
    // column also shares the leftover width so the table always fills.
    min: modelColPx,
    grow: 1.2,
    cellClassName: "model",
    render: (model) => {
      const retest = retestChecks?.get(model.id);
      return (
        <div className="model-line">
          <span
            className="mono model-id"
            title={
              model.name && model.name.trim() !== model.id.trim()
                ? `${model.id} — ${model.name}`
                : model.id
            }
          >
            {model.id}
          </span>
          {retest?.origin === "new" ? (
            <Badge tone="accent">{t("retest.newModel")}</Badge>
          ) : null}
          {isFree(model) ? <Badge tone="ok">{t("table.free")}</Badge> : null}
        </div>
      );
    },
  });
  if (retestChecks) {
    columns.push({
      key: "retest",
      header: t("retest.column"),
      min: 196,
      grow: 1.2,
      cellClassName: "retest-col",
      render: (model) => {
        if (probingModelId === model.id) {
          return (
            <div className="model-retest-cell">
              <Badge tone="accent">{t("retest.testingModel")}</Badge>
            </div>
          );
        }
        const check = retestChecks.get(model.id);
        if (!check) {
          return (
            <div className="model-retest-cell">
              <span
                className="muted retest-not-tested"
                title={t("retest.notTestedHint")}
              >
                {t("retest.notTested")}
              </span>
            </div>
          );
        }
        const tone =
          check.status === "usable"
            ? "ok"
            : check.status === "unusable"
              ? "danger"
              : "warn";
        return (
          <div className="model-retest-cell">
            <div className="model-retest-head">
              <Badge tone={tone}>{t(`retest.status.${check.status}`)}</Badge>
              {check.status === "unusable" &&
              check.listed !== false &&
              !model.disabled &&
              onDisableModel ? (
                <button
                  type="button"
                  className="link-btn retest-disable-btn"
                  disabled={disablingModelId != null}
                  title={t("retest.disableHint")}
                  onClick={(event) => {
                    event.stopPropagation();
                    onDisableModel(model.id);
                  }}
                >
                  {disablingModelId === model.id
                    ? t("retest.disabling")
                    : t("retest.disableModel")}
                </button>
              ) : null}
            </div>
            <span className="retest-model-meta muted">
              {check.httpStatus != null ? `HTTP ${check.httpStatus} · ` : ""}
              {check.latencyMs} ms
              {check.attempts > 1
                ? ` · ${t("retest.retryCount").replace(
                    "{n}",
                    String(check.attempts - 1),
                  )}`
                : ""}
            </span>
            {check.listed === false ? (
              <span className="retest-model-detail warn">
                {t("retest.notListed")}
              </span>
            ) : null}
            {check.detail ? (
              <span className="retest-model-detail" title={check.detail}>
                {check.detail}
              </span>
            ) : null}
          </div>
        );
      },
    });
  }
  columns.push({
    key: "context",
    header: sortHeader("context", t("table.context")),
    min: 56,
    grow: 0.5,
    cellClassName: "num",
    render: (model) => compactNumber(model.context),
  });
  columns.push({
    key: "output",
    header: sortHeader("output", t("table.output")),
    min: 56,
    grow: 0.5,
    cellClassName: "num",
    render: (model) => compactNumber(model.output),
  });
  columns.push({
    key: "costInput",
    header: sortHeader("costInput", t("table.inputPrice")),
    min: 92,
    grow: 0.6,
    cellClassName: "num price",
    render: (model) => metered(model.costInput),
  });
  columns.push({
    key: "costOutput",
    header: sortHeader("costOutput", t("table.outputPrice")),
    min: 92,
    grow: 0.6,
    cellClassName: "num price",
    render: (model) => metered(model.costOutput),
  });
  columns.push({
    key: "status",
    header: t("table.status"),
    min: retestChecks ? 118 : 64,
    grow: 0.5,
    cellClassName: "status",
    render: (model) => {
      const retest = retestChecks?.get(model.id);
      if (retest?.listed === false) {
        return (
          <div className="model-status-cell">
            <Badge tone="warn">{t("retest.delisted")}</Badge>
            {onRemoveModel ? (
              <button
                type="button"
                className="link-btn retest-remove-btn"
                disabled={removingModelId != null}
                title={t("retest.removeHint")}
                onClick={(event) => {
                  event.stopPropagation();
                  onRemoveModel(model.id);
                }}
              >
                {removingModelId === model.id
                  ? t("retest.removing")
                  : t("retest.removeModel")}
              </button>
            ) : null}
          </div>
        );
      }
      return model.disabled ? (
        <Badge tone="warn">{t("status.disabled")}</Badge>
      ) : (
        <Badge tone="ok">{t("status.enabled")}</Badge>
      );
    },
  });

  return (
    <DataTable<ModelSummary>
      columns={columns}
      rows={visible}
      rowKeyOf={(model) => model.id}
      drag={
        canReorder
          ? {
              droppableId,
              draggableId: (model) => `${droppableId}|${model.id}`,
              canDrag: () => true,
            }
          : undefined
      }
      onRowClick={selectable && onToggle ? (model) => onToggle(model.id) : undefined}
      rowClassName={(model) => {
        const check = retestChecks?.get(model.id);
        const classes: string[] = [];
        if (model.disabled && check?.origin !== "new") classes.push("row-disabled");
        if (check?.status === "unusable") classes.push("row-unusable");
        return classes.join(" ");
      }}
      footer={
        ordered.length > limit ? (
          <button
            type="button"
            className="link-btn table-more"
            onClick={() => setShowAll((v) => !v)}
          >
            {showAll
              ? t("action.collapse")
              : `${t("action.expand")} · ${ordered.length}`}
          </button>
        ) : null
      }
    />
  );
}
