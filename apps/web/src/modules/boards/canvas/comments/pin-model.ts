import { parseCommentAnchor, type CommentAnchor } from '@/shell/sdk';

/**
 * Comment pins (BRD-FR-39): the model between the shell's comment threads and the canvas. A thread
 * is anchored to an item (`{ item }`) or to a point of the board; a pin shows the thread's count
 * and is hidden while the thread is resolved.
 */

/** The part of a shell `CommentThread` the pins read. */
export interface ThreadLike {
  root: {
    id: string;
    /** As the server sent it; `buildPins` parses it. */
    anchor?: unknown;
    resolved_at?: string | null | undefined;
    deleted_at?: string | null | undefined;
    body_md: string;
    author_user_id: string;
  };
  replies: readonly { deleted_at?: string | null | undefined }[];
}

export type PinTarget = { kind: 'item'; itemId: string } | { kind: 'point'; x: number; y: number };

export interface Pin {
  /** The id of the thread's root comment. */
  id: string;
  anchor: CommentAnchor;
  target: PinTarget;
  /** Comments in the thread (root and replies), deleted ones not counted. */
  count: number;
  resolved: boolean;
  /** The root's text, for the list. */
  excerpt: string;
  authorId: string;
}

export interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}

const POINT_AREA = 160;

function targetOf(anchor: CommentAnchor): PinTarget | null {
  if ('item' in anchor) return { kind: 'item', itemId: anchor.item };
  return Number.isFinite(anchor.x) && Number.isFinite(anchor.y)
    ? { kind: 'point', x: anchor.x, y: anchor.y }
    : null;
}

/** The anchored threads as pins, in thread order; the board-level thread (no anchor) is not a pin. */
export function buildPins(threads: readonly ThreadLike[]): Pin[] {
  return threads.flatMap(({ root, replies }) => {
    const anchor = parseCommentAnchor(root.anchor);
    if (anchor === null) return [];
    const target = targetOf(anchor);
    if (target === null) return [];
    const count =
      (root.deleted_at == null ? 1 : 0) +
      replies.filter((reply) => reply.deleted_at == null).length;
    if (count === 0) return [];
    return [
      {
        id: root.id,
        anchor,
        target,
        count,
        resolved: root.resolved_at != null,
        excerpt: root.body_md,
        authorId: root.author_user_id,
      },
    ];
  });
}

/** The pins drawn on the canvas: resolved threads are hidden. */
export function visiblePins(pins: readonly Pin[]): Pin[] {
  return pins.filter((pin) => !pin.resolved);
}

/** The pins of the header list's Open or Resolved tab. */
export function filterPins(pins: readonly Pin[], filter: 'open' | 'resolved'): Pin[] {
  return pins.filter((pin) => pin.resolved === (filter === 'resolved'));
}

/** Where an anchor sits in the world: an item's top-right corner, or its point. Null: the item is gone. */
export function anchorWorldPoint(
  anchor: CommentAnchor,
  rectOf: (itemId: string) => Rect | undefined,
): { x: number; y: number } | null {
  const target = targetOf(anchor);
  if (target === null) return null;
  if (target.kind === 'point') return { x: target.x, y: target.y };
  const rect = rectOf(target.itemId);
  return rect ? { x: rect.x + rect.w, y: rect.y } : null;
}

/** Where the pin sits in the world. */
export function pinWorldPoint(
  pin: Pin,
  rectOf: (itemId: string) => Rect | undefined,
): { x: number; y: number } | null {
  return anchorWorldPoint(pin.anchor, rectOf);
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

/** The pin of the thread with this root comment, if it has one. */
export function pinById(pins: readonly Pin[], id: string): Pin | undefined {
  return pins.find((pin) => pin.id === id);
}

/**
 * Where each pin stands among the pins of its own anchor, 0 for the first: several threads can
 * share an item or a point, and each keeps its own pin beside the others.
 */
export function stackIndexes(pins: readonly Pin[]): Map<string, number> {
  const seen: Pin[] = [];
  const indexes = new Map<string, number>();
  for (const pin of pins) {
    indexes.set(pin.id, seen.filter((other) => sameAnchor(other.anchor, pin.anchor)).length);
    seen.push(pin);
  }
  return indexes;
}

/** What a jump to the pin brings into view: the item, or a small area around the point. */
export function jumpRect(pin: Pin, rectOf: (itemId: string) => Rect | undefined): Rect | null {
  if (pin.target.kind === 'point') {
    return {
      x: pin.target.x - POINT_AREA / 2,
      y: pin.target.y - POINT_AREA / 2,
      w: POINT_AREA,
      h: POINT_AREA,
    };
  }
  const rect = rectOf(pin.target.itemId);
  return rect ? { x: rect.x, y: rect.y, w: rect.w, h: rect.h } : null;
}

/** The anchor of a thread started by a comment request (the item under it, else the point). */
export function commentAnchorFor(request: {
  point: { x: number; y: number };
  itemId?: string;
}): CommentAnchor {
  return request.itemId === undefined
    ? { x: request.point.x, y: request.point.y }
    : { item: request.itemId };
}
