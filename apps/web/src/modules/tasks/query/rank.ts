import { generateKeyBetween } from 'fractional-indexing';
import type { MoveTask, TaskStatus } from '../types';

export const canReorder = (group: string, order: string): boolean =>
  group === 'status' && order === 'manual';
interface Anchor {
  key: string;
  status: TaskStatus;
  rank: string;
}
export interface RankedMove {
  body: MoveTask;
  fields: { status: TaskStatus; rank?: string };
}

export function moveWithAnchors(
  status: TaskStatus,
  anchors: { after?: Anchor; before?: Anchor },
  manual = true,
): RankedMove {
  const result: RankedMove = { body: { status }, fields: { status } };
  if (!manual) return result;
  const after = anchors.after?.status === status ? anchors.after : undefined;
  const before = anchors.before?.status === status ? anchors.before : undefined;
  if (after) result.body.after = after.key;
  if (before) result.body.before = before.key;
  if (after && before && after.rank >= before.rank) return result;
  try {
    result.fields.rank = generateKeyBetween(after?.rank ?? null, before?.rank ?? null);
  } catch {
    /* A stale or invalid rank is left to the server. */
  }
  return result;
}
