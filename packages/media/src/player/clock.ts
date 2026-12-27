/**
 * The three clocks of a recorded meeting (CC3 plan D5) and the one pure mapping between
 * them. The same mapping and vectors live in `crates/modules/meetings/impl/src/media/clock.rs`.
 *
 * - the **transcript clock**: milliseconds from the first transcript line (links, transcript lines
 *   and chapters use it);
 * - **absolute time**: milliseconds since the Unix epoch;
 * - the **playback clock**: the parts back to back, pauses removed. Each part has an `offsetMs` on
 *   it, and its own HLS timeline starts at 0 (part-local time).
 */

/** One packaged part on the clocks. Times are milliseconds. */
export interface PartClock {
  id: string;
  /** When the part started, since the Unix epoch. */
  startedMs: number;
  durationMs: number;
  /** Where the part starts on the playback clock. */
  offsetMs: number;
}

/** Where a moment lands on the playback clock. */
export type Playback =
  /** Inside a part. */
  | { kind: 'at'; ms: number }
  /** Before a part, in a pause or before the first part: the start of the next part. */
  | { kind: 'next'; ms: number }
  /** After the last part ended: the line has no play control. */
  | { kind: 'none' };

/** Lays parts (ordered by start) back to back: `[id, startedMs, durationMs]`. */
export function layout(parts: readonly (readonly [string, number, number])[]): PartClock[] {
  let offset = 0;
  return parts.map(([id, startedMs, duration]) => {
    const durationMs = Math.max(0, duration);
    const part = { id, startedMs, durationMs, offsetMs: offset };
    offset += durationMs;
    return part;
  });
}

/** The length of the playback timeline. */
export function totalMs(parts: readonly PartClock[]): number {
  const last = parts[parts.length - 1];
  return last ? last.offsetMs + last.durationMs : 0;
}

/** Absolute time to the playback clock. */
export function absoluteToPlayback(parts: readonly PartClock[], absoluteMs: number): Playback {
  for (const p of parts) {
    if (absoluteMs < p.startedMs) return { kind: 'next', ms: p.offsetMs };
    const ended = p.startedMs + p.durationMs;
    if (absoluteMs < ended || (p.durationMs === 0 && absoluteMs === p.startedMs)) {
      return { kind: 'at', ms: p.offsetMs + (absoluteMs - p.startedMs) };
    }
  }
  return { kind: 'none' };
}

/** Transcript time to the playback clock. */
export function transcriptToPlayback(
  parts: readonly PartClock[],
  anchorMs: number,
  transcriptMs: number,
): Playback {
  return absoluteToPlayback(parts, anchorMs + transcriptMs);
}

/**
 * Playback time to transcript time (highlighting the current line, "Copy link at current time");
 * `undefined` after the end of the timeline.
 */
export function playbackToTranscript(
  parts: readonly PartClock[],
  anchorMs: number,
  playbackMs: number,
): number | undefined {
  for (let i = parts.length - 1; i >= 0; i -= 1) {
    const p = parts[i];
    if (p && playbackMs >= p.offsetMs) {
      return playbackMs <= p.offsetMs + p.durationMs
        ? p.startedMs + (playbackMs - p.offsetMs) - anchorMs
        : undefined;
    }
  }
  return undefined;
}

/** A moment in a part's own timeline (cue times). */
export function partLocal(part: PartClock, absoluteMs: number): number {
  return absoluteMs - part.startedMs;
}

/** The index of the part that plays at a playback time (the last one starting at or before it). */
export function partAt(parts: readonly { offsetMs: number }[], playbackMs: number): number {
  for (let i = parts.length - 1; i >= 0; i -= 1) {
    if (playbackMs >= (parts[i]?.offsetMs ?? 0)) return i;
  }
  return 0;
}
