import type { ProblemDocument } from '@wrapt/api-client/query';
import type { SearchResultsDto } from '@wrapt/api-client/platform';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { createMockSearchProvider } from '@/shell/mocks/search';
import { searchMockCrm } from './crm';
import { searchMockMeetings } from './meetings';
import { currentMockSession, mockState, mockUserOf } from './state';

/** The time the stand-in takes to answer, as the in-process provider did in the app. */
const SEARCH_DELAY_MS = 150;

/**
 * `GET /api/v1/search` over the in-process provider's data (plan D16): what `pnpm dev:mock`
 * answers now that the shell searches over HTTP. Hits the caller's data classes do not allow
 * are neither listed nor counted; no session is a 401.
 */
export const searchHandlers: HttpHandler[] = [
  http.get<never, never, SearchResultsDto | ProblemDocument>(
    '/api/v1/search',
    async ({ request }) => {
      const session = currentMockSession();
      const mockUser = session ? mockUserOf(session.userId) : undefined;
      if (!session || !mockUser) {
        const body: ProblemDocument = {
          type: 'https://wrapt.example/problems/unauthenticated',
          title: 'Sign in to continue',
          status: 401,
          code: 'unauthenticated',
        };
        return HttpResponse.json(body, {
          status: 401,
          headers: { 'Content-Type': 'application/problem+json' },
        });
      }
      const role = mockState.users.find((u) => u.id === mockUser.user.id)?.role ?? mockUser.role;
      const params = new URL(request.url).searchParams;
      const kinds = params.get('kinds');
      const limit = Number(params.get('limit') ?? '5');
      const provider = createMockSearchProvider({
        user: { role, dataClasses: mockUser.dataClasses.map((c) => `dc:${c}`) },
        delayMs: SEARCH_DELAY_MS,
      });
      const query = params.get('q') ?? '';
      const kindList = kinds ? kinds.split(',') : undefined;
      const { groups: found } = await provider.search(query, {
        limit: Number.isFinite(limit) ? limit : 5,
        ...(kindList ? { kinds: kindList.filter((k) => k !== 'meeting') } : {}),
        signal: request.signal,
      });
      // Meetings come from the Meetings mock (transcript hits carry `M-41@00:01:40` anchors), as
      // the real provider returns them; the shell fixtures' static meetings are dropped.
      const groups = found.filter((g) => g.kind !== 'meeting');
      if (!kindList || kindList.includes('meeting')) {
        const hits = searchMockMeetings(query, session.userId);
        const needle = query.trim().toLowerCase();
        const at = (text: string | undefined) => {
          const out: [number, number][] = [];
          const lower = (text ?? '').toLowerCase();
          if (needle === '' || lower.length !== (text ?? '').length) return out;
          for (
            let from = lower.indexOf(needle);
            from >= 0;
            from = lower.indexOf(needle, from + needle.length)
          )
            out.push([from, from + needle.length]);
          return out;
        };
        if (hits.length > 0) {
          const first = groups.findIndex((g) => g.kind !== 'task');
          groups.splice(first < 0 ? groups.length : first, 0, {
            kind: 'meeting',
            total_estimate: hits.length,
            items: hits.slice(0, Number.isFinite(limit) ? limit : 5).map((h) => ({
              ...h,
              highlights: { title: at(h.title), snippet: at(h.snippet) },
            })),
          });
        }
      }
      // The CRM answers its own kinds from the CRM mock (the shell fixtures' companies are other keys).
      const crmKinds = ['company', 'person', 'deal'];
      const crm = searchMockCrm(
        params.get('q') ?? '',
        kinds ? kinds.split(',') : undefined,
        mockUser.user.id,
      );
      const crmGroups = crmKinds.flatMap((kind) => {
        const inKind = crm.filter((hit) => hit.kind === kind);
        if (inKind.length === 0) return [];
        const needle = (params.get('q') ?? '').trim().toLowerCase();
        const marks = (text: string | null): [number, number][] => {
          const at = text?.toLowerCase().indexOf(needle) ?? -1;
          return at < 0 ? [] : [[at, at + needle.length]];
        };
        return [
          {
            kind,
            total_estimate: inKind.length,
            items: inKind.slice(0, Number.isFinite(limit) ? limit : 5).map((hit) => ({
              ...hit,
              snippet: null,
              anchor: null,
              anchor_detail: null,
              highlights: { title: marks(hit.title), snippet: [] },
              more_anchors: [],
              score: 1,
            })),
            next_cursor: null,
          },
        ];
      });
      const own = groups.filter((g) => !crmKinds.includes(g.kind));
      const body: SearchResultsDto = {
        groups: [
          ...own.map((g) => ({
            kind: g.kind,
            total_estimate: g.total_estimate,
            next_cursor: null,
            items: g.items.map((i, index) => ({
              ref: i.ref,
              kind: i.kind,
              title: i.title,
              subtitle: i.subtitle ?? null,
              snippet: i.snippet ?? null,
              anchor: i.anchor ?? null,
              anchor_detail: null,
              highlights: {
                title: i.highlights.title.map(([a, b]) => [a, b]),
                snippet: i.highlights.snippet.map(([a, b]) => [a, b]),
              },
              chip: i.chip,
              more_anchors: [],
              score: 1 / (index + 1),
            })),
          })),
          ...crmGroups,
        ],
        next_cursor: null,
        truncated: false,
      };
      return HttpResponse.json(body, { headers: { 'Cache-Control': 'no-store' } });
    },
  ),
];
