import { auxQueryOptions, moduleRequest, type PlatformPath } from '@/shell/sdk';

/*
 * The viewer count history (`boards_viewers_history`): aggregates only, no person is named. The
 * shapes mirror the generated `ViewerHistory` schema (the platform barrel does not export it).
 */

export type ViewerRange = 'day' | 'week' | 'month';

export interface ViewerPoint {
  /** The start of the point's span (UTC). */
  at: string;
  peak_viewers: number;
  peak_editors: number;
}

export interface ViewerHistory {
  range: ViewerRange;
  step_seconds: number;
  /** Oldest first; spans with nobody are left out. */
  items: ViewerPoint[];
}

const HISTORY = '/api/v1/boards/{key}/viewers/history' satisfies PlatformPath;

/** `['boards', 'aux', 'viewers', 'B-7:day']`: `GET /api/v1/boards/{key}/viewers/history`. */
export const viewerHistoryQuery = (ref: string, range: ViewerRange) =>
  auxQueryOptions<ViewerHistory>({
    module: 'boards',
    name: 'viewers',
    params: `${ref}:${range}`,
    fetch: (signal) =>
      moduleRequest<ViewerHistory>('GET', HISTORY, {
        pathParams: { key: ref },
        query: { range },
        signal,
      }),
  });
