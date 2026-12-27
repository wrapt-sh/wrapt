import { auxKey } from '@wrapt/api-client/query';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterContextProvider,
} from '@tanstack/react-router';
import { useEffect, useState, type ReactNode } from 'react';
import type { Person } from '@/shell/sdk';
import type { BoardColumn, DealCard } from '../types';

/** Fixtures and a provider for the Board stories and the card tests (fictional data). */
export const storyOwner: Person = {
  id: 'person-1',
  handle: '@maya',
  display_name: 'Maya Lind',
  avatar_url: null,
  active: true,
};
export const storyNow = new Date('2026-10-20T12:00:00Z');
export const storyZone = 'UTC';
/** The counted unit's wording a pipeline supplies (`pricing.unit_label`, `unit_label_plural`). */
export const storyUnit = { singular: 'seat', plural: 'seats' } as const;

export function storyCard(patch: Partial<DealCard> = {}): DealCard {
  return {
    id: '0192f3c0-0000-7000-8000-000000000001',
    deal: 'D-1',
    company: 'C-1',
    company_name: 'Kestrel Robotics',
    owner_id: storyOwner.id,
    stage: 'inbound',
    status: 'open',
    rank: 'a0',
    stage_entered_at: '2026-10-17T09:00:00.000Z',
    closed_at: null,
    value_cents: 360_000,
    seats: 60,
    use_cases: ['Sales'],
    existing_customer: false,
    customer_badge: null,
    lost_reason: null,
    next_action: { kind: 'meeting', due: '2026-10-21', suggested: false, task_key: 'T-301' },
    meeting_count: 1,
    task_count: 2,
    version: 1,
    ...patch,
  };
}

export function storyColumn(
  key: string,
  name: string,
  kind: BoardColumn['kind'],
  cards: DealCard[],
  patch: Partial<BoardColumn> = {},
): BoardColumn {
  return {
    key,
    name,
    kind,
    count: cards.length,
    value_cents: kind === 'lost' ? 0 : cards.reduce((sum, c) => sum + (c.value_cents ?? 0), 0),
    total_cents: kind === 'lost' ? 0 : cards.reduce((sum, c) => sum + (c.value_cents ?? 0), 0),
    without_value: cards.filter((c) => c.value_cents == null && c.value_one_time_cents == null)
      .length,
    cards,
    next_cursor: null,
    ...patch,
  };
}

/** The real directory SDK with a cached person, in isolated presentation tests and stories. */
export function BoardStoryProvider({ children }: { children: ReactNode }) {
  const [state] = useState(() => {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    client.setQueryData(auxKey('shell', 'person', { id: storyOwner.id }), storyOwner);
    const router = createRouter({
      routeTree: createRootRoute(),
      history: createMemoryHistory({ initialEntries: ['/'] }),
      context: { shell: { user: { ...storyOwner, name: storyOwner.display_name }, api: {} } },
    });
    return { client, router };
  });
  useEffect(
    () => () => {
      state.client.clear();
    },
    [state],
  );
  return (
    <QueryClientProvider client={state.client}>
      <RouterContextProvider router={state.router}>{children}</RouterContextProvider>
    </QueryClientProvider>
  );
}
