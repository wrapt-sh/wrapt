import { parseCommentAnchor, type CommentAnchor, type CommentDto } from './api';

export interface CommentThread {
  root: CommentDto;
  replies: CommentDto[];
  orphan: boolean;
}
const compare = (a: CommentDto, b: CommentDto) =>
  Date.parse(a.created_at) - Date.parse(b.created_at) || a.id.localeCompare(b.id);

/** Resolve ancestors once, flattening historical nested replies without dropping tombstones. */
export function buildThreads(rows: readonly CommentDto[]): CommentThread[] {
  const sorted = [...new Map(rows.map((row) => [row.id, row])).values()].sort(compare);
  const byId = new Map(sorted.map((row) => [row.id, row])),
    rootFor = new Map<string, string>();
  const roots = new Map<string, CommentThread>();
  for (const row of sorted) {
    let ancestor = row;
    const path: string[] = [],
      seen = new Set<string>();
    while (
      !rootFor.has(ancestor.id) &&
      ancestor.parent_id &&
      byId.has(ancestor.parent_id) &&
      !seen.has(ancestor.id)
    ) {
      seen.add(ancestor.id);
      path.push(ancestor.id);
      ancestor = byId.get(ancestor.parent_id) ?? ancestor;
    }
    // Cycles are malformed server data: choose a deterministic root and keep every row.
    const id =
      rootFor.get(ancestor.id) ??
      (seen.has(ancestor.id) ? ([...seen].sort()[0] ?? ancestor.id) : ancestor.id);
    for (const child of [...path, row.id]) rootFor.set(child, id);
    const root = byId.get(id) ?? row;
    let thread = roots.get(id);
    if (!thread) {
      thread = {
        root,
        replies: [],
        orphan: Boolean(root.parent_id && (!byId.has(root.parent_id) || seen.has(ancestor.id))),
      };
      roots.set(id, thread);
    }
    if (row.id !== id) thread.replies.push(row);
  }
  return [...roots.values()].sort((a, b) => compare(a.root, b.root));
}

/** Whether two anchors are the same place: the same item, or the same point. */
export function sameAnchor(
  a: CommentAnchor | null | undefined,
  b: CommentAnchor | null | undefined,
): boolean {
  if (a == null || b == null) return a == null && b == null;
  if ('item' in a || 'item' in b) return 'item' in a && 'item' in b && a.item === b.item;
  return a.x === b.x && a.y === b.y;
}

/** A stable text key for an anchor, for draft keys and React keys. */
export function anchorKey(anchor: CommentAnchor): string {
  return 'item' in anchor ? `#${anchor.item}` : `@${String(anchor.x)},${String(anchor.y)}`;
}

/**
 * The rows of the threads whose root has this anchor (`null`: roots with none). Replies carry no
 * anchor of their own; they belong to their root's thread.
 */
export function rowsForAnchor(
  rows: readonly CommentDto[],
  anchor: CommentAnchor | null,
): CommentDto[] {
  return buildThreads(rows)
    .filter((thread) => sameAnchor(parseCommentAnchor(thread.root.anchor), anchor))
    .flatMap((thread) => [thread.root, ...thread.replies]);
}

/** The rows of the one thread whose root is `rootId` (none: no such thread). */
export function rowsForRoot(rows: readonly CommentDto[], rootId: string): CommentDto[] {
  return buildThreads(rows)
    .filter((thread) => thread.root.id === rootId)
    .flatMap((thread) => [thread.root, ...thread.replies]);
}
