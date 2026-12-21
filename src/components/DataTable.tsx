import {
  Draggable,
  Droppable,
  type DraggableProvided,
  type DraggableStateSnapshot,
} from "@hello-pangea/dnd";
import { useRef, type ReactNode } from "react";

export interface DataTableColumn<T> {
  key: string;
  header: ReactNode;
  /** Minimum width in px — the content-hug base (e.g. canvas-measured). */
  min: number;
  /** Flexible share (fr) of the leftover width, so all columns together sum
   * exactly to the table width and keep adapting on window resize.
   * 0 = fixed at min. Default 1. */
  grow?: number;
  /** Extra classes for the cell (e.g. "num", "pick", "model", "status"). */
  cellClassName?: string;
  render: (row: T) => ReactNode;
}

export interface DataTableDragSpec<T> {
  droppableId: string;
  draggableId: (row: T) => string;
  canDrag?: (row: T) => boolean;
}

/** Measure a string with the table's mono font. Falls back to a per-character
 * estimate when canvas is unavailable. */
export function measureTextWidth(
  text: string,
  font = "11.5px ui-monospace, SFMono-Regular, Menlo, monospace",
): number {
  const ctx = document.createElement("canvas").getContext("2d");
  if (!ctx) return text.length * 7.2;
  ctx.font = font;
  return ctx.measureText(text).width;
}

/** Column template: every column is `minmax(min, grow·fr)` — the min keeps the
 * content hug, the fr share distributes the leftover so the columns always sum
 * exactly to the table width and keep adapting when the window resizes.
 * (Explicit px/minmax tracks are used because WebKit's intrinsic
 * `max-content` / `fit-content(%)` grid sizing is unreliable.) */
function gridTemplate<T>(columns: DataTableColumn<T>[]): string {
  return columns
    .map((column) => `minmax(${Math.round(column.min)}px, ${column.grow ?? 1}fr)`)
    .join(" ");
}

export function DataTable<T>({
  columns,
  rows,
  rowKeyOf,
  drag,
  onRowClick,
  rowClassName,
  maxHeight = 420,
  footer,
  label,
}: {
  columns: DataTableColumn<T>[];
  rows: T[];
  rowKeyOf: (row: T) => string;
  drag?: DataTableDragSpec<T>;
  onRowClick?: (row: T) => void;
  rowClassName?: (row: T) => string;
  maxHeight?: number;
  footer?: ReactNode;
  /** Accessible name; when set the table becomes a labelled, keyboard
   * scrollable region (the grid can overflow horizontally on narrow views). */
  label?: string;
}) {
  const template = gridTemplate(columns);
  const dragEnabled = Boolean(drag);

  function renderRow(row: T, provided?: {
    provided: DraggableProvided;
    snapshot: DraggableStateSnapshot;
  }) {
    const rowId = rowKeyOf(row);
    return (
      <DataTableRow
        key={rowId}
        row={row}
        columns={columns}
        provided={provided?.provided}
        snapshot={provided?.snapshot}
        onRowClick={onRowClick}
        rowClassName={rowClassName?.(row) ?? ""}
        rowId={rowId}
      />
    );
  }

  const body =
    dragEnabled && drag ? (
      <Droppable droppableId={drag.droppableId} type="MODEL">
        {(provided) => (
          <div
            className="model-grid-body"
            ref={provided.innerRef}
            {...provided.droppableProps}
            style={{ maxHeight }}
          >
            {rows.map((row, index) => (
              <Draggable
                key={rowKeyOf(row)}
                draggableId={drag.draggableId(row)}
                index={index}
                isDragDisabled={drag.canDrag?.(row) === false}
              >
                {(dp, snapshot) => renderRow(row, { provided: dp, snapshot })}
              </Draggable>
            ))}
            {provided.placeholder}
          </div>
        )}
      </Droppable>
    ) : (
      <div className="model-grid-body" style={{ maxHeight }}>
        {rows.map((row) => renderRow(row))}
      </div>
    );

  return (
    <div
      className="model-grid"
      style={{ "--model-cols": template } as React.CSSProperties}
      role={label ? "region" : undefined}
      aria-label={label}
      tabIndex={label ? 0 : undefined}
    >
      <div className="model-grid-row head">
        {columns.map((column) => (
          <span
            key={column.key}
            className={`mg-cell ${column.cellClassName ?? ""}`}
          >
            {column.header}
          </span>
        ))}
      </div>
      {body}
      {footer}
    </div>
  );
}

function DataTableRow<T>({
  row,
  columns,
  provided,
  snapshot,
  onRowClick,
  rowClassName,
  rowId,
}: {
  row: T;
  columns: DataTableColumn<T>[];
  provided?: DraggableProvided;
  snapshot?: DraggableStateSnapshot;
  onRowClick?: (row: T) => void;
  rowClassName?: string;
  rowId: string;
}) {
  const isDragging = snapshot?.isDragging ?? false;
  const pressRef = useRef<{ x: number; y: number } | null>(null);

  // A near-stationary release counts as a click; anything that moved (or
  // released on a nested control) does not.
  function handleClick(event: React.MouseEvent<HTMLDivElement>) {
    if (!onRowClick) return;
    const target = event.target as HTMLElement;
    if (target.closest("input, button, a, select, textarea, label")) return;
    const start = pressRef.current;
    pressRef.current = null;
    if (start) {
      const distance = Math.hypot(event.clientX - start.x, event.clientY - start.y);
      if (distance > 5 || isDragging) return;
    }
    onRowClick(row);
  }

  return (
    <div
      ref={provided?.innerRef}
      {...provided?.draggableProps}
      {...(provided?.dragHandleProps ?? {})}
      onPointerDown={(event) => {
        pressRef.current = { x: event.clientX, y: event.clientY };
      }}
      onPointerCancel={() => {
        pressRef.current = null;
      }}
      onClick={handleClick}
      title={provided ? rowId : undefined}
      className={[
        "model-grid-row",
        provided ? "is-draggable" : "",
        onRowClick ? "is-selectable" : "",
        rowClassName,
        isDragging ? "is-dragging" : "",
      ]
        .filter(Boolean)
        .join(" ")}
    >
      {columns.map((column) => (
        <span
          key={column.key}
          className={`mg-cell ${column.cellClassName ?? ""}`}
        >
          {column.render(row)}
        </span>
      ))}
    </div>
  );
}
