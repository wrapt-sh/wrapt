import { http, HttpResponse, type HttpHandler } from 'msw';
import { mockBoardRole, mockBoards } from './boards';
import { authenticate, problem } from './http';

/**
 * `GET /api/v1/boards/{key}/viewers/history?range=day|week|month` for `pnpm dev:mock` and the
 * tests: the mockup's counts (`BD_VIEWERS`) as points, oldest first, aggregates only. A board
 * that was never opened has none, as the server leaves empty spans out.
 */

const DAY = [1, 1, 2, 3, 3, 4, 5, 4, 4, 3, 3, 2, 3, 4, 6, 5, 3, 2, 2, 1];
const WEEK = [3, 4, 2, 5, 6, 3, 1];
const MONTH = [4, 6, 3, 5, 7, 2, 4, 6, 8, 5, 3, 6];
const SERIES = {
  day: { peaks: DAY, step: 3600 },
  week: { peaks: WEEK, step: 86400 },
  month: { peaks: MONTH, step: 86400 * 2 },
} as const;

export const boardViewerHandlers: HttpHandler[] = [
  http.get('/api/v1/boards/:key/viewers/history', ({ request, params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const param = String(params['key']);
    const board =
      mockBoards.boards.get(param.toUpperCase()) ??
      [...mockBoards.boards.values()].find((b) => b.id === param);
    if (board === undefined || mockBoardRole(board.key) === undefined) {
      return problem(404, 'not_found', 'Board not found');
    }
    const asked = new URL(request.url).searchParams.get('range') ?? 'day';
    if (asked !== 'day' && asked !== 'week' && asked !== 'month') {
      return problem(422, 'validation_failed', 'Invalid range');
    }
    const { peaks, step } = SERIES[asked];
    const end = Math.floor(Date.now() / 1000 / step) * step;
    const items =
      board.itemCount === 0
        ? []
        : peaks.map((viewers, i) => ({
            at: new Date((end - (peaks.length - 1 - i) * step) * 1000).toISOString(),
            peak_viewers: viewers,
            peak_editors: Math.max(1, Math.floor(viewers / 2)),
          }));
    return HttpResponse.json(
      { range: asked, step_seconds: step, items },
      { headers: { 'Cache-Control': 'no-store' } },
    );
  }),
];
