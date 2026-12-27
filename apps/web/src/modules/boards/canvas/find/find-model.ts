/** The position of the active hit after a step: forward or back, wrapping around the list. */
export function stepIndex(current: number, count: number, direction: 1 | -1): number {
  if (count <= 0) return 0;
  return (current + direction + count) % count;
}

/** The "n of m" label of the find bar; "No results" when there is a query but no hit. */
export function findLabel(query: string, count: number, index: number): string {
  if (query.trim() === '') return '';
  if (count === 0) return 'No results';
  return `${String(index + 1)} of ${String(count)}`;
}
