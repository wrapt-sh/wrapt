import type { CSSProperties } from 'react';

/** Categorical series slot: 1..6 are `--s1..--s6`, `other` is the grey fold-in (ADR-0023). */
export type Slot = 1 | 2 | 3 | 4 | 5 | 6 | 'other';

export function slotColor(slot: Slot): string {
  return slot === 'other' ? 'var(--fg-3)' : `var(--s${String(slot)})`;
}

/** Visually hidden, still read by screen readers. */
export const srOnly: CSSProperties = {
  position: 'absolute',
  width: 1,
  height: 1,
  margin: -1,
  padding: 0,
  overflow: 'hidden',
  // The classic visually-hidden recipe; `clip` is deprecated in the CSS types but still honoured.
  // eslint-disable-next-line @typescript-eslint/no-deprecated
  clip: 'rect(0 0 0 0)',
  whiteSpace: 'nowrap',
  border: 0,
};

/** Splits points into runs of consecutive non-null values: a null breaks the line. */
export function runsOf<T extends { y: number | null }>(
  points: readonly T[],
): (T & { y: number })[][] {
  const runs: (T & { y: number })[][] = [];
  let cur: (T & { y: number })[] = [];
  for (const p of points) {
    if (p.y == null || !Number.isFinite(p.y)) {
      if (cur.length) runs.push(cur);
      cur = [];
    } else cur.push(p as T & { y: number });
  }
  if (cur.length) runs.push(cur);
  return runs;
}
