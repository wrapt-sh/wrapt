import type { Paths } from '@wrapt/api-client/client';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { authenticate, decodeCursor, encodeCursor, listParams, pageLimit, problem } from './http';

type LinksPage =
  Paths['/api/v1/refs/{ref}/links']['get']['responses'][200]['content']['application/json'];
export type MockLinkItem = LinksPage['groups'][number]['items'][number];

export interface LinksRequestLog {
  subject: string;
  query: URLSearchParams;
}

/** The link graph the stand-in answers from: the subject's incoming links, newest first. */
export const mockLinks = {
  /** Incoming links per subject ref. */
  incoming: new Map<string, MockLinkItem[]>(),
  requests: [] as LinksRequestLog[],
  /** Answer every request with this status until cleared (tests). */
  failWith: undefined as number | undefined,
  /** Delay every answer by this many ms (tests). */
  delayMs: 0,
};

let sequence = 0;
const TITLES: Record<string, string> = {
  'T-205': 'Rollout plan for the pricing page',
  'T-210': 'Write the launch checklist',
  'T-209': 'Move thread VMs to base image wrapt-2026.10.18',
  'T-212': 'Rotate shared account automatically on rate limit',
  'N-4': 'Pricing page copy',
  'N-7': 'Beta feedback summary',
  'M-41': 'Weekly product sync',
  'C-12': 'Northwind Traders',
  'TH-1': 'Quality Check: failing tests in PR comment',
};
const TYPES: Record<string, string> = {
  T: 'task',
  N: 'note',
  M: 'meeting',
  C: 'company',
  TH: 'thread',
};

/** A fictional incoming link whose other end is `other`. */
export function mockLinkItem(
  other: string,
  kind: string,
  extra: Partial<MockLinkItem> = {},
): MockLinkItem {
  sequence++;
  const prefix = other.split('-')[0] ?? 'T';
  return {
    link_id: `0198f0c0-3000-7000-8000-${String(sequence).padStart(12, '0')}`,
    kind,
    source: 'user',
    anchor: null,
    created_at: new Date(Date.UTC(2026, 9, 20, 9, 0, 0) + sequence * 60_000).toISOString(),
    direction: 'in',
    other: {
      ref: other,
      id: `0198f0c0-3100-7000-8000-${String(sequence).padStart(12, '0')}`,
      module: TYPES[prefix] === 'task' ? 'tasks' : (TYPES[prefix] ?? 'tasks') + 's',
      entity_type: TYPES[prefix] ?? 'task',
      title: TITLES[other] ?? `Fictional ${other}`,
      chip_state: null,
      state: 'active',
    },
    ...extra,
  };
}

export function resetMockLinks(): void {
  mockLinks.incoming = new Map([
    [
      'N-4',
      [
        mockLinkItem('M-41', 'mentions'),
        mockLinkItem('N-7', 'mentions'),
        mockLinkItem('T-205', 'attached'),
        mockLinkItem('T-210', 'attached'),
        mockLinkItem('C-12', 'attached'),
      ],
    ],
    ['N-14', [mockLinkItem('T-209', 'attached'), mockLinkItem('T-212', 'attached')]],
    // T-1: the page attached to it (the Notes fixture N-4) first, and a page that mentions it.
    ['T-1', [mockLinkItem('N-4', 'attached'), mockLinkItem('N-7', 'mentions')]],
  ]);
  mockLinks.requests = [];
  mockLinks.failWith = undefined;
  mockLinks.delayMs = 0;
}
resetMockLinks();

/** Groups by kind and entity type in order of first appearance, as the server does. */
function grouped(items: readonly MockLinkItem[]): LinksPage['groups'] {
  const groups: LinksPage['groups'] = [];
  for (const item of items) {
    let group = groups.find(
      (g) => g.kind === item.kind && g.entity_type === item.other.entity_type,
    );
    if (!group) {
      group = { kind: item.kind, entity_type: item.other.entity_type, items: [] };
      groups.push(group);
    }
    group.items.push(item);
  }
  return groups;
}

/** `GET /api/v1/refs/{ref}/links` (ADR-0008): paged by an opaque offset cursor. */
export const linkHandlers: HttpHandler[] = [
  http.get<{ ref: string }>('/api/v1/refs/:ref/links', async ({ params, request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const query = listParams(request, [
      'direction',
      'kind',
      'prefix',
      'cursor',
      'limit',
      'include_inactive',
    ]);
    if (query instanceof Response) return query;
    const subject = decodeURIComponent(params.ref);
    mockLinks.requests.push({ subject, query });
    if (mockLinks.delayMs > 0) await new Promise((r) => setTimeout(r, mockLinks.delayMs));
    if (mockLinks.failWith !== undefined) return problem(mockLinks.failWith, 'internal');
    const limit = pageLimit(query);
    if (limit instanceof Response) return limit;
    const cursor = query.get('cursor');
    const offset = cursor === null ? 0 : (decodeCursor(cursor) as { offset?: number } | undefined);
    if (typeof offset === 'object' && typeof offset.offset !== 'number')
      return problem(400, 'invalid_query', 'Invalid cursor');
    const start = typeof offset === 'number' ? offset : (offset?.offset ?? 0);
    const direction = query.get('direction') ?? 'both';
    const kind = query.get('kind');
    const prefix = query.get('prefix');
    const all = (mockLinks.incoming.get(subject) ?? []).filter(
      (i) =>
        (direction === 'in' || direction === 'both') &&
        (kind === null || i.kind === kind) &&
        (prefix === null || i.other.ref.startsWith(`${prefix}-`)),
    );
    const slice = all.slice(start, start + limit);
    const next = start + limit < all.length ? encodeCursor({ offset: start + limit }) : null;
    const body: LinksPage = { groups: grouped(slice), next_cursor: next };
    return HttpResponse.json(body, { headers: { 'Cache-Control': 'no-store' } });
  }),
];
