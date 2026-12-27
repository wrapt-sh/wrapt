import type {
  Workspace,
  WorkspaceColumn,
  WorkspaceDetail,
  WorkspaceList,
} from '@wrapt/api-client/platform';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { FIXTURE_COMPANIES, STAGES } from './crm-fixtures';
import { authenticate, problem, roleOf, type Authed } from './http';

/*
 * The Workspaces reads for `pnpm dev:mock` and the tests (DT6b I3), with the mockup's fictional
 * data (`mockup/data.js` WORKSPACES): six workspaces with their CRM company chip, weekly active
 * users and the two account metrics of the mockup. MRR and plan appear only for callers with
 * `dc:revenue`, as the server does. The shapes are the server's.
 */

const COLUMNS: WorkspaceColumn[] = [
  { key: 'imports', label: 'Imports, 7d' },
  { key: 'quality_check_runs', label: 'Quality Check runs, 7d' },
];

/** Name, company (the CRM fixture's index), weekly active users, the two metrics, MRR and plan. */
const ROWS: [string, number, number, number, number, [number, string] | null][] = [
  ['northwind', 8, 31, 212, 41, [450_000, 'Team']],
  ['pinecrest', 11, 96, 388, 77, [1_200_000, 'Business']],
  ['quillstack', 9, 22, 141, 9, [90_000, 'Team']],
  ['fernhill', 10, 28, 97, 4, [60_000, 'Team']],
  ['tessellate-trial', 2, 4, 9, 2, null],
  ['kestrel-trial', 1, 3, 2, 0, null],
];

const NAMESPACE = 'acme';
const CREATED = '2026-08-04T09:00:00Z';

function workspace(row: (typeof ROWS)[number], revenue: boolean): Workspace {
  const [name, company, wau, intents, gates, mrr] = row;
  const fixture = FIXTURE_COMPANIES[company - 1];
  const stage = STAGES.find((s) => s.key === fixture?.stage);
  return {
    namespace: NAMESPACE,
    account_id: name,
    name,
    created_at: CREATED,
    company: fixture
      ? {
          key: `C-${String(company)}`,
          name: fixture.name,
          stage: stage ? { key: stage.key, label: stage.name } : null,
        }
      : null,
    weekly_active_users: wau,
    metrics: [
      { key: 'imports', value: intents },
      { key: 'quality_check_runs', value: gates },
    ],
    revenue:
      revenue && mrr
        ? { mrr_cents: mrr[0], currency: 'usd', plan: mrr[1], status: 'paying' }
        : null,
  };
}

const hasRevenue = (auth: Authed): boolean => auth.user.dataClasses.includes('revenue');

function guard(): Authed | Response {
  const auth = authenticate();
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'guest' ? problem(404, 'not_found', 'Not found') : auth;
}

export const workspaceHandlers: HttpHandler[] = [
  http.get('/api/v1/product/workspaces', ({ request }) => {
    const auth = guard();
    if (auth instanceof Response) return auth;
    const url = new URL(request.url);
    const q = (url.searchParams.get('q') ?? '').trim().toLowerCase();
    const limit = Number(url.searchParams.get('limit') ?? 50);
    const cursor = url.searchParams.get('cursor');
    if (!Number.isInteger(limit) || limit < 1 || limit > 200)
      return problem(422, 'validation_failed', 'Invalid body', {
        errors: [{ pointer: '/limit', code: 'invalid_limit', message: 'The limit is 1 to 200.' }],
      });
    const start = cursor === null ? 0 : /^o:(\d+)$/.test(cursor) ? Number(cursor.slice(2)) : -1;
    if (start < 0)
      return problem(422, 'validation_failed', 'Invalid body', {
        errors: [
          { pointer: '/cursor', code: 'invalid_cursor', message: 'Not a cursor of this list.' },
        ],
      });
    const revenue = hasRevenue(auth);
    const matching = [...ROWS]
      .filter((r) => r[0].includes(q))
      .sort((a, b) => b[2] - a[2] || a[0].localeCompare(b[0]));
    const page = matching.slice(start, start + limit);
    const body: WorkspaceList = {
      items: page.map((r) => workspace(r, revenue)),
      columns: COLUMNS,
      revenue,
      total: matching.length,
      next_cursor:
        start + page.length < matching.length ? `o:${String(start + page.length)}` : null,
    };
    return HttpResponse.json(body);
  }),
  http.get<{ namespace: string; account_id: string }>(
    '/api/v1/product/workspaces/:namespace/:account_id',
    ({ params }) => {
      const auth = guard();
      if (auth instanceof Response) return auth;
      const row = ROWS.find((r) => r[0] === params.account_id);
      if (!row || params.namespace !== NAMESPACE) return problem(404, 'not_found', 'Not found');
      // 28 days up to today, oldest first: a gentle weekly rhythm around the weekly total.
      const today = Date.parse('2026-10-19T00:00:00Z');
      const body: WorkspaceDetail = {
        workspace: workspace(row, hasRevenue(auth)),
        columns: COLUMNS,
        activity: Array.from({ length: 28 }, (_, i) => {
          const day = new Date(today - (27 - i) * 86_400_000);
          const weekend = day.getUTCDay() === 0 || day.getUTCDay() === 6;
          return {
            date: day.toISOString().slice(0, 10),
            active_users: weekend ? Math.round(row[2] / 8) : Math.round(row[2] / 2 + (i % 5)),
          };
        }),
      };
      return HttpResponse.json(body);
    },
  ),
];
