import { createContext, useContext } from "react";
import type { DropResult } from "@hello-pangea/dnd";

export type DragHandler = (result: DropResult) => void;

export interface DragRegistry {
  /** Register a drop handler for a droppable id; returns an unregister fn. */
  register: (droppableId: string, handler: DragHandler) => () => void;
}

/**
 * A single `DragDropContext` covers both the provider list and the (nested)
 * model tables. Model tables keep their own sort/filter logic, so they
 * register a handler here keyed by droppable id instead of lifting that logic
 * all the way up.
 */
export const DragRegistryContext = createContext<DragRegistry | null>(null);

export function useDragRegistry(): DragRegistry | null {
  return useContext(DragRegistryContext);
}
