import type { CompanyRow, PersonRow } from '@wrapt/api-client/platform';
import { screen, waitFor } from '@testing-library/react';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { worker } from '@/mocks/browser';
import { resetMockCrm } from '@/mocks/crm';
import { MAYA, resetWorld, startApp, stopAllApps } from '../journeys/widget-app';

/*
 * ADR-0020 in real Chromium, where rows have layout: Companies and Contacts above 200 rows mount a
 * window, not 1,000 rows. Jsdom has no layout, so `Virtualise.test.tsx` covers what does not depend
 * on it (the row count for assistive tech, peek, Load more). Fictional data only.
 */
const TOTAL = 1000;
const BOUND = 120;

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

beforeEach(async () => {
  await resetWorld(MAYA);
  resetMockCrm();
});
afterEach(() => {
  stopAllApps();
  worker.resetHandlers();
});

describe('CRM lists above 200 rows in Chromium', { timeout: 30_000 }, () => {
  it('Companies mounts a window of 1,000 rows', async () => {
    worker.use(
      http.get('/api/v1/companies', () =>
        HttpResponse.json({ items: companies(), next_cursor: 'more' }),
      ),
    );
    await startApp('/crm/companies');
    const table = await screen.findByRole('table', { name: 'Companies' }, { timeout: 15_000 });
    await waitFor(() => {
      expect(table.querySelectorAll('tbody tr[data-company]').length).toBeGreaterThan(0);
    });
    const mounted = table.querySelectorAll('tbody tr[data-company]').length;
    expect(mounted).toBeLessThan(BOUND);
    expect(table).toHaveAttribute('aria-rowcount', String(TOTAL + 1));
    expect(table.querySelector('[data-table-spacer]')).not.toBeNull();
  });

  it('Contacts mounts a window of 1,000 rows', async () => {
    worker.use(
      http.get('/api/v1/people', () => HttpResponse.json({ items: people(), next_cursor: 'more' })),
    );
    await startApp('/crm/people');
    const table = await screen.findByRole('table', { name: 'Contacts' }, { timeout: 15_000 });
    await waitFor(() => {
      expect(table.querySelectorAll('tbody tr[data-person]').length).toBeGreaterThan(0);
    });
    expect(table.querySelectorAll('tbody tr[data-person]').length).toBeLessThan(BOUND);
    expect(table).toHaveAttribute('aria-rowcount', String(TOTAL + 1));
  });
});
