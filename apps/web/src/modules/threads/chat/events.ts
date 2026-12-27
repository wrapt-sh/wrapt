import type { EventView, ThreadEventV1 } from '../types';

/** A stream chunk that carries the event itself, not a pointer. */
export function isEvent(data: unknown): data is ThreadEventV1 {
  if (typeof data !== 'object' || data === null) return false;
  const d = data as { v?: unknown; seq?: unknown; kind?: unknown };
  return d.v === 1 && typeof d.seq === 'number' && typeof d.kind === 'string';
}

/** The pointer the server sends for a chunk over 7,500 bytes (ADR-0005): `{channel, offset, len}`. */
export function pointerOffset(data: unknown): number | undefined {
  if (typeof data !== 'object' || data === null) return undefined;
  const d = data as { channel?: unknown; offset?: unknown; len?: unknown };
  return typeof d.channel === 'string' && typeof d.offset === 'number' && typeof d.len === 'number'
    ? d.offset
    : undefined;
}

/** Events merged by `seq` (a later copy of a seq is ignored), oldest first. */
export function mergeEvents(...sources: readonly (readonly ThreadEventV1[])[]): ThreadEventV1[] {
  const bySeq = new Map<number, ThreadEventV1>();
  for (const source of sources)
    for (const event of source) if (!bySeq.has(event.seq)) bySeq.set(event.seq, event);
  return [...bySeq.values()].sort((a, b) => a.seq - b.seq);
}

/**
 * `GET /events` types an event as `{kind: string, data: unknown}` (the kind is an open string
 * for forward compatibility); the timeline reads the kinds it knows and skips the rest.
 */
export function asEvents(events: readonly EventView[]): ThreadEventV1[] {
  return events as unknown as ThreadEventV1[];
}
