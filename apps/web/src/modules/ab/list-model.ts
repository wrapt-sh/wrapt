import { tabOf } from './format';
import type { ExperimentStatus, ExperimentSummary, Tab } from './types';

/** The sub line of the view bar (mockup `sub`). */
export const abSubtitle = (running: string): string =>
  `${running} running · every test starts from a task`;

/** The keys of the rows, for `j` and `k`. */
export const rowKeys = (rows: readonly ExperimentSummary[]): string[] => rows.map((r) => r.key);

/** The key `j` (1) or `k` (-1) moves to; stays on the first or last row at an end. */
export function neighbour(
  keys: readonly string[],
  current: string | undefined,
  step: 1 | -1,
): string | undefined {
  if (keys.length === 0) return undefined;
  const at = current === undefined ? -1 : keys.indexOf(current);
  return keys[Math.min(keys.length - 1, Math.max(0, at + step))];
}

/**
 * The tab shown: the URL's, else Running; else All when the open test is not running, so a link
 * to a draft or a past test lands on a list that holds it (the mockup opens a ref on All). The
 * open test's status comes from its own read, not from the loaded rows, which are one page.
 */
export function effectiveTab(
  chosen: Tab | undefined,
  openStatus: ExperimentStatus | undefined,
): Tab {
  if (chosen) return chosen;
  return openStatus !== undefined && tabOf(openStatus) !== 'running' ? 'all' : 'running';
}
