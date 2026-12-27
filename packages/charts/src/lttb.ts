export interface XY {
  x: number;
  y: number;
}

/**
 * Largest-triangle-three-buckets downsampling (ADR-0023): keeps the first and last point and, in
 * each bucket, the point that makes the largest triangle with its neighbours, so peaks survive.
 * Returns the input points themselves, in order.
 */
export function lttb<T extends XY>(data: readonly T[], threshold: number): T[] {
  const n = data.length;
  if (threshold >= n || threshold < 3) return [...data];
  const out: T[] = [data[0] as T];
  const every = (n - 2) / (threshold - 2);
  let a = 0;
  for (let i = 0; i < threshold - 2; i += 1) {
    const nextStart = Math.floor((i + 1) * every) + 1;
    const nextEnd = Math.min(Math.floor((i + 2) * every) + 1, n);
    let avgX = 0;
    let avgY = 0;
    for (let j = nextStart; j < nextEnd; j += 1) {
      avgX += (data[j] as T).x;
      avgY += (data[j] as T).y;
    }
    const count = Math.max(1, nextEnd - nextStart);
    avgX /= count;
    avgY /= count;
    const start = Math.floor(i * every) + 1;
    const end = Math.min(Math.floor((i + 1) * every) + 1, n - 1);
    const pa = data[a] as T;
    let best = start;
    let bestArea = -1;
    for (let j = start; j < end; j += 1) {
      const p = data[j] as T;
      const area = Math.abs((pa.x - avgX) * (p.y - pa.y) - (pa.x - p.x) * (avgY - pa.y));
      if (area > bestArea) {
        bestArea = area;
        best = j;
      }
    }
    out.push(data[best] as T);
    a = best;
  }
  out.push(data[n - 1] as T);
  return out;
}

/** About two points per horizontal pixel (ADR-0023). */
export function maxPointsFor(plotWidth: number): number {
  return Math.max(3, Math.floor(plotWidth * 2));
}
