import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it } from 'vitest';
import { mockProduct } from '@/mocks/product-analytics';
import { open, server, setupProductWorld } from './harness';

setupProductWorld();

afterEach(() => {
  server.events.removeAllListeners();
});

interface Seen {
  body: Record<string, unknown> | undefined;
}

function queries(): Seen[] {
  const seen: Seen[] = [];
  server.events.on('request:start', ({ request }) => {
    const url = new URL(request.url);
    if (request.method !== 'POST' || url.pathname !== '/api/v1/analytics:query') return;
    const entry: Seen = { body: undefined };
    seen.push(entry);
    void request
      .clone()
      .json()
      .then((b: Record<string, unknown>) => {
        entry.body = b;
      });
  });
  return seen;
}
const last = async (seen: Seen[]) => {
  await waitFor(() => {
    expect(seen.at(-1)?.body).toBeDefined();
  });
  return seen.at(-1)?.body as Record<string, unknown>;
};

const encode = (value: unknown): string => encodeURIComponent(JSON.stringify(value));

async function pick(user: ReturnType<typeof userEvent.setup>, name: string, option: string) {
  await user.click(screen.getByRole('combobox', { name }));
  await user.click(await screen.findByRole('option', { name: option }));
}

const trendInsight = {
  id: '0192f3a0-0000-7000-8000-000000000691',
  kind: 'trend' as const,
  name: 'Repo connections per workspace',
  namespace: 'acme',
  owner_id: '0192f3a0-0000-7000-8000-000000000001',
  query: {
    kind: 'trend',
    namespace: 'acme',
    range: { last: '26w' },
    grain: 'day',
    series: [
      { id: 'A', event: 'repo_connected', measure: { type: 'count' } },
      { id: 'B', event: 'account_created', measure: { type: 'unique', unit: 'account' } },
    ],
    formula: 'A / B',
  },
  version: 1,
  created_at: '2026-10-20T09:00:00Z',
  created_by: '0192f3a0-0000-7000-8000-000000000001',
  updated_at: '2026-10-20T09:00:00Z',
  updated_by: '0192f3a0-0000-7000-8000-000000000001',
};
const breakdownInsight = {
  ...trendInsight,
  id: '0192f3a0-0000-7000-8000-000000000692',
  kind: 'breakdown' as const,
  name: 'Sessions by country',
  query: {
    kind: 'breakdown',
    namespace: 'acme',
    range: { last: '4w' },
    fields: ['country'],
    measure: { id: 'A', event: 'import_started', measure: { type: 'count' } },
  },
};

describe('Explore in the URL and saved insights (DT6b I5b)', () => {
  it('opens a link with series, formula, split, range and grain and sends that query', async () => {
    const seen = queries();
    await open(
      `/product/explore?series=${encode(['A|repo_connected|count|', 'B|account_created|unique_account|'])}&formula=${encodeURIComponent('A / B')}&split=country&range=26&grain=day`,
    );
    expect(await screen.findByRole('combobox', { name: 'Event B' })).toHaveTextContent(
      'Account created',
    );
    expect(screen.getByRole('textbox', { name: 'Formula' })).toHaveValue('A / B');
    expect(await last(seen)).toMatchObject({
      kind: 'trend',
      grain: 'day',
      range: { last: '26w' },
      formula: 'A / B',
      breakdown: ['country'],
      series: [
        { id: 'A', event: 'repo_connected', measure: { type: 'count' } },
        { id: 'B', event: 'account_created', measure: { type: 'unique', unit: 'account' } },
      ],
    });
  });

  it('writes an edit into the URL, so the query is a link', async () => {
    const user = userEvent.setup();
    const { router } = await open('/product/explore');
    await screen.findByRole('combobox', { name: 'Event A' });
    await pick(user, 'Event A', 'Repo connected');
    await user.click(screen.getByRole('button', { name: 'Add series' }));
    await user.type(screen.getByRole('textbox', { name: 'Formula' }), 'A / B');
    await waitFor(() => {
      const search = router.state.location.search as { series?: string[]; formula?: string };
      expect(search.series?.[0]).toBe('A|repo_connected|count|');
      expect(search.series).toHaveLength(2);
      expect(search.formula).toBe('A / B');
    });
  });

  it('opens a saved trend from the picker, and keeps it as the first change is made', async () => {
    mockProduct.insights.push(trendInsight as never, breakdownInsight as never);
    const user = userEvent.setup();
    const seen = queries();
    const { router } = await open('/product/explore');
    await screen.findByRole('combobox', { name: 'Event A' });
    await pick(user, 'Saved insight', 'Repo connections per workspace');
    expect(await screen.findByRole('combobox', { name: 'Event B' })).toHaveTextContent(
      'Account created',
    );
    expect(screen.getByRole('textbox', { name: 'Formula' })).toHaveValue('A / B');
    await waitFor(async () => {
      expect(await last(seen)).toMatchObject({
        grain: 'day',
        range: { last: '26w' },
        formula: 'A / B',
      });
    });
    // A change writes the whole view out: the insight leaves the URL, its settings stay.
    await user.click(screen.getByRole('button', { name: 'Remove series B' }));
    await waitFor(() => {
      const search = router.state.location.search as Record<string, unknown>;
      expect(search).not.toHaveProperty('insight');
      expect(search).toMatchObject({
        series: ['A|repo_connected|count|'],
        grain: 'day',
        range: 26,
      });
    });
    await waitFor(async () => {
      expect(await last(seen)).toMatchObject({ grain: 'day', range: { last: '26w' } });
    });
  });

  it('opens a saved breakdown in breakdown mode', async () => {
    mockProduct.insights.push(trendInsight as never, breakdownInsight as never);
    const seen = queries();
    await open(`/product/explore?insight=${breakdownInsight.id}&mode=breakdown`);
    await waitFor(async () => {
      expect(await last(seen)).toMatchObject({
        kind: 'breakdown',
        fields: ['country'],
        range: { last: '4w' },
        measure: { event: 'import_started' },
      });
    });
    expect(await screen.findByRole('combobox', { name: 'Event A' })).toHaveTextContent(
      'Import started',
    );
  });
});
