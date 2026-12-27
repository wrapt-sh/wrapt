import type { CompanyRow, PersonRow } from '@wrapt/api-client/platform';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { open, server, setupCrmWorld } from './harness';

setupCrmWorld();

/** ADR-0020: lists over 200 rows mount a window. Jsdom has no layout, so the window size is proven in `Virtualise.browser.test.tsx`. */
const TOTAL = 1000;

const id = (n: number) => `019a0000-0000-7000-8000-${String(n).padStart(12, '0')}`;

const companies = (): CompanyRow[] =>
  Array.from({ length: TOTAL }, (_, i) => ({
    id: id(i),
    key: `C-${String(i + 1)}`,
    name: `Fixture Company ${String(i + 1)}`,
    primary_domain: `fixture-${String(i + 1)}.example`,
    owner_id: null,
    relationship: 'prospect',
    status: 'active',
    stage: null,
    deal: null,
    value_cents: null,
    next_action: null,
    closed_deal: null,
    closed_stage: null,
    use_cases: [],
    seats: null,
    last_activity_at: null,
    last_meeting_at: null,
    next_meeting_at: null,
    created_at: '2026-10-01T09:00:00Z',
    updated_at: '2026-10-01T09:00:00Z',
    signals: { new: 0, total: 0 },
    revenue: null,
  }));

const people = (): PersonRow[] =>
  Array.from({ length: TOTAL }, (_, i) => ({
    id: id(i),
    key: `P-${String(i + 1)}`,
    full_name: `Fixture Person ${String(i + 1)}`,
    title: `Title ${String(i + 1)}`,
    company: null,
    last_meeting_at: null,
    pii_masked: false,
    email: `person-${String(i + 1)}@fixture.example`,
    status: 'active',
    created_at: '2026-10-01T09:00:00Z',
  }));

const bodyRows = (table: HTMLElement, attribute: string) =>
  table.querySelectorAll(`tbody tr[${attribute}]`);

describe('Companies list above 200 rows', { timeout: 30_000 }, () => {
  it('reports every row to assistive tech and keeps sort, peek and Load more', async () => {
    server.use(
      http.get('/api/v1/companies', () =>
        HttpResponse.json({ items: companies(), next_cursor: 'more' }),
      ),
    );
    const user = userEvent.setup();
    const { router } = await open('/crm/companies');
    const table = await screen.findByRole('table', { name: 'Companies' });
    await waitFor(() => {
      expect(bodyRows(table, 'data-company').length).toBeGreaterThan(0);
    });
    const mounted = bodyRows(table, 'data-company').length;
    expect(mounted).toBeGreaterThan(0);
    expect(table).toHaveAttribute('aria-rowcount', String(TOTAL + 1));
    expect(screen.getByRole('button', { name: 'Load more' })).toBeVisible();
    expect(within(table).getByRole('button', { name: /Company/ })).toBeVisible();
    // jsdom has no layout, so which rows are in the window is not fixed: open the first mounted one.
    const first = Number(bodyRows(table, 'data-company')[0]?.getAttribute('data-index')) + 1;
    await user.click(within(table).getByText(`fixture-${String(first)}.example`));
    await waitFor(() => {
      expect(router.state.location.search.peek).toBe(`C-${String(first)}`);
    });
  });
});

describe('Contacts list above 200 rows', { timeout: 30_000 }, () => {
  it('reports every row to assistive tech and keeps peek and Load more', async () => {
    server.use(
      http.get('/api/v1/people', () => HttpResponse.json({ items: people(), next_cursor: 'more' })),
    );
    const user = userEvent.setup();
    const { router } = await open('/crm/people');
    const table = await screen.findByRole('table', { name: 'Contacts' });
    await waitFor(() => {
      expect(bodyRows(table, 'data-person').length).toBeGreaterThan(0);
    });
    const mounted = bodyRows(table, 'data-person').length;
    expect(mounted).toBeGreaterThan(0);
    expect(table).toHaveAttribute('aria-rowcount', String(TOTAL + 1));
    expect(screen.getByRole('button', { name: 'Load more' })).toBeVisible();
    const first = Number(bodyRows(table, 'data-person')[0]?.getAttribute('data-index')) + 1;
    await user.click(within(table).getByText(`Title ${String(first)}`));
    await waitFor(() => {
      expect(router.state.location.search.peek).toBe(`P-${String(first)}`);
    });
  });
});
