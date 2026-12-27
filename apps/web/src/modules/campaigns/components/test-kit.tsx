import axe from 'axe-core';
import { auxKey, entityKey, listKey, unwrap, type FetchResultLike } from '@wrapt/api-client/query';
import { QueryClient, QueryClientProvider, type QueryKey } from '@tanstack/react-query';
import { render, type RenderResult } from '@testing-library/react';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import type { ReactElement, ReactNode } from 'react';
import { afterAll, afterEach, beforeAll, vi, type Mock } from 'vitest';
import type { Campaign, CampaignPage, Template } from '../types';

/*
 * Shared setup of the Campaigns screen tests: the shell SDK with plain query options (as in
 * `api.test.ts`), a router whose `navigate` is a spy, an MSW server that records each request and
 * answers from the test, and fixture builders. Not a test file: tests import it.
 */

/**
 * Runs axe over `container` and returns the critical and serious violations only. Contrast is
 * off: jsdom has no layout.
 */
export async function runAxe(container: Element) {
  const results = await axe.run(container, { rules: { 'color-contrast': { enabled: false } } });
  return results.violations
    .filter((v) => v.impact === 'critical' || v.impact === 'serious')
    .map((v) => ({ id: v.id, impact: v.impact, help: v.help, nodes: v.nodes.map((n) => n.html) }));
}

export const navigate: Mock<(arg?: unknown) => void> = vi.fn();
export const notify: Mock<(arg?: unknown) => void> = vi.fn();
/** The bindings the screen registered with `useShortcut`, by id. */
export const shortcuts = new Map<string, { run: () => void }>();

export const viewer = {
  id: 'u-sofia',
  name: 'Sofia Reyes',
  handle: '@sreyes',
  role: 'admin' as 'admin' | 'member' | 'guest',
};
export const PEOPLE = [
  { id: 'u-sofia', handle: '@sreyes', display_name: 'Sofia Reyes', avatar_url: null, active: true },
  { id: 'u-marcus', handle: '@mchen', display_name: 'Marcus Chen', avatar_url: null, active: true },
];

/** `vi.mock('@/shell/sdk', ...)` body: the real SDK with the data layer and shell hooks swapped. */
export function sdkMock(sdk: Record<string, unknown>): Record<string, unknown> {
  const options = <T,>(
    queryKey: QueryKey,
    fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>,
  ) => ({
    queryKey,
    queryFn: async ({ signal }: { signal: AbortSignal }) => unwrap(await fetch(signal)),
  });
  type Fetch<T> = (signal: AbortSignal) => Promise<FetchResultLike<T>>;
  return {
    ...sdk,
    entityQueryOptions: <T,>(a: { module: 'campaigns'; ref: string; fetch: Fetch<T> }) =>
      options(entityKey(a.module, a.ref), a.fetch),
    listQueryOptions: <T,>(a: {
      module: 'campaigns';
      collection: string;
      params?: unknown;
      fetch: Fetch<T>;
    }) => options(listKey(a.module, a.collection, a.params), a.fetch),
    auxQueryOptions: <T,>(a: {
      module: 'campaigns';
      name: string;
      params?: unknown;
      fetch: Fetch<T>;
    }) => options(auxKey(a.module, a.name, a.params), a.fetch),
    invalidateQueries: vi.fn(() => Promise.resolve()),
    ViewBarSlot: ({ children }: { children: ReactNode }) => <>{children}</>,
    useShortcut: (binding: { id: string; run: () => void }) => {
      shortcuts.set(binding.id, binding);
    },
    useShortcutScope: () => undefined,
    useAllPeople: () => ({ data: PEOPLE, isPending: false }),
    useCurrentUser: () => viewer,
    notify,
  };
}

/** `vi.mock('@tanstack/react-router', ...)` body: `useRouter().navigate` is the spy. */
export function routerMock(original: Record<string, unknown>): Record<string, unknown> {
  return { ...original, useRouter: () => ({ navigate }), useSearch: () => ({}) };
}

/** What `navigate` last received as a search update, applied to `previous`. */
export function lastSearch(previous: Record<string, unknown> = {}): Record<string, unknown> {
  const call = navigate.mock.calls.at(-1)?.[0] as
    { search: (p: Record<string, unknown>) => Record<string, unknown> } | undefined;
  if (!call) throw new Error('navigate was not called');
  return call.search(previous);
}

export interface Seen {
  method: string;
  path: string;
  params: URLSearchParams;
  body: unknown;
  headers: Headers;
}
export const seen: Seen[] = [];
export type Reply = { status?: number; body?: unknown };
let responder: (request: Seen) => Reply = () => ({ body: {} });
export const respondWith = (fn: (request: Seen) => Reply): void => {
  responder = fn;
};
export const requestsTo = (method: string, path: string): Seen[] =>
  seen.filter((r) => r.method === method && r.path === path);

export const server = setupServer(
  http.all('/api/v1/*', async ({ request }) => {
    const text = await request.text();
    const url = new URL(request.url);
    const entry: Seen = {
      method: request.method,
      path: url.pathname,
      params: url.searchParams,
      body: text === '' ? undefined : (JSON.parse(text) as unknown),
      headers: request.headers,
    };
    seen.push(entry);
    const { status = 200, body = {} } = responder(entry);
    return HttpResponse.json(body as never, {
      status,
      headers: status >= 400 ? { 'Content-Type': 'application/problem+json' } : {},
    });
  }),
);

/** Starts the server for the file and resets what a test changes. Call once at the top level. */
export function installServer(): void {
  beforeAll(() => {
    server.listen({ onUnhandledFrame: 'error' });
  });
  afterEach(() => {
    seen.length = 0;
    responder = () => ({ body: {} });
    shortcuts.clear();
    viewer.role = 'admin';
    vi.clearAllMocks();
  });
  afterAll(() => {
    server.close();
  });
}

export function renderWithQuery(ui: ReactElement): RenderResult {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } });
  return render(ui, {
    wrapper: ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    ),
  });
}

const SOFIA = { id: 'u-sofia', name: 'Sofia Reyes', handle: '@sreyes' };

export function makeCampaign(key: string, over: Partial<Campaign> = {}): Campaign {
  return {
    key,
    id: `id-${key}`,
    version: 1,
    slug: key.toLowerCase(),
    name: `Campaign ${key}`,
    type: 'paid_ads',
    status: 'live',
    owner: SOFIA,
    team: [],
    visibility: 'org',
    start: '2026-10-06',
    end: '2026-11-20',
    budget_planned: { amount_minor: 250000, currency: 'USD' },
    spend_total: null,
    audience: '',
    channels: ['LinkedIn'],
    description: null,
    links: [],
    template_id: null,
    launched_at: null,
    stopped_at: null,
    stop: null,
    paused_note: null,
    closed_at: null,
    verdict: null,
    goal: null,
    not_trackable_reason: null,
    allowed_actions: [],
    created_at: '2026-10-01T09:00:00Z',
    updated_at: '2026-10-01T09:00:00Z',
    ...over,
  };
}

export const page = (
  items: Campaign[],
  next_cursor: string | null = null,
  total?: number,
): CampaignPage => ({
  items,
  next_cursor,
  ...(total === undefined ? {} : { total }),
});

export const TEMPLATES: Template[] = [
  {
    id: 'tpl-launch',
    type: 'launch',
    label: 'Launch',
    channels: ['Blog', 'Email'],
    goal_suggestion: { metric_key: 'MET-3', label: 'Signups', measurable: true },
    milestone_tasks: ['Brief', 'Landing page', 'Announce'],
    sections: [],
    built_in: true,
    version: 1,
    updated_at: '2026-10-01T09:00:00Z',
    funnel_emphasis: null,
  },
  {
    id: 'tpl-webinar',
    type: 'webinar',
    label: 'Webinar',
    channels: ['Zoom', 'LinkedIn'],
    goal_suggestion: { metric_key: 'MET-12', label: 'Webinar registrations', measurable: false },
    milestone_tasks: ['Speakers', 'Slides'],
    sections: [],
    built_in: true,
    version: 1,
    updated_at: '2026-10-01T09:00:00Z',
    funnel_emphasis: null,
  },
  {
    id: 'tpl-other',
    type: 'other',
    label: 'Other',
    channels: [],
    goal_suggestion: null,
    milestone_tasks: [],
    sections: [],
    built_in: true,
    version: 1,
    updated_at: '2026-10-01T09:00:00Z',
    funnel_emphasis: null,
  },
];
