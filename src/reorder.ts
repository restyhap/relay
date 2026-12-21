/**
 * Immutable index-based array move. Used by both the provider and model drag
 * handlers; index-based to match `@hello-pangea/dnd`'s
 * `source.index`/`destination.index`.
 */
export function arrayMove<T>(items: T[], from: number, to: number): T[] {
  if (from === to || from < 0 || to < 0 || from >= items.length) return items;
  const next = items.slice();
  const [moved] = next.splice(from, 1);
  next.splice(to, 0, moved);
  return next;
}
