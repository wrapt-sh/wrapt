import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it } from 'vitest';
import { runAxe } from '../axe';
import { open, server, setupProductWorld } from './harness';

setupProductWorld();

afterEach(() => {
  server.events.removeAllListeners();
});

/** The filters of every metric series query, in order. */
function seriesFilters(): unknown[] {
  const seen: unknown[] = [];
  server.events.on('request:start', ({ request }) => {
    const url = new URL(request.url);
    if (request.method !== 'POST' || !/\/analytics\/metrics\/MET-\d+:query$/.test(url.pathname))
      return;
    void request
      .clone()
      .json()
      .then((b: { filters?: unknown; range: { last: string } }) => {
        // The tabs ask for four buckets; the chart asks for the range.
        if (b.range.last === '12w') seen.push(b.filters ?? null);
      });
  });
  return seen;
}

async function addFilter(user: ReturnType<typeof userEvent.setup>, field: string, value: string) {
  await user.click(await screen.findByRole('button', { name: 'Filter' }));
  const dialog = within(await screen.findByRole('dialog', { name: 'Add filter' }));
  await user.click(dialog.getByRole('combobox', { name: 'Field' }));
  await user.click(await screen.findByRole('option', { name: field }));
  await user.type(dialog.getByRole('textbox', { name: 'Value' }), value);
  await user.click(dialog.getByRole('button', { name: 'Add filter' }));
}

describe('Metrics filters (DT6b I5b, PA-FR-26)', () => {
  it('adds a filter to the URL and the query, shows a chip, and removes it again', async () => {
    const sent = seriesFilters();
    const user = userEvent.setup();
    const { router } = await open('/product');
    await addFilter(user, 'account.plan', 'team');
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ filter: ['account.plan:eq:team'] });
    });
    const chips = within(await screen.findByRole('list', { name: 'Filters' }));
    expect(chips.getByText('account.plan is team')).toBeVisible();
    await waitFor(() => {
      expect(sent.at(-1)).toEqual([{ field: 'account.plan', op: 'eq', value: 'team' }]);
    });
    await user.click(chips.getByRole('button', { name: 'Remove filter account.plan is team' }));
    await waitFor(() => {
      expect(router.state.location.search).not.toHaveProperty('filter');
      expect(screen.queryByRole('list', { name: 'Filters' })).toBeNull();
    });
  });

  it('opens a link with filters already applied', async () => {
    const sent = seriesFilters();
    await open('/product?filter=%5B%22country%3Ain%3ADE%2CFR%22%5D');
    expect(await screen.findByText('country is one of DE, FR')).toBeVisible();
    await waitFor(() => {
      expect(sent.at(-1)).toEqual([{ field: 'country', op: 'in', value: ['DE', 'FR'] }]);
    });
  });

  it('has no axe violations with a filter and the dialog open', async () => {
    const user = userEvent.setup();
    const { container } = await open('/product?filter=%5B%22country%3Aeq%3ADE%22%5D');
    await screen.findByText('country is DE');
    expect(await runAxe(container)).toEqual([]);
    await user.click(await screen.findByRole('button', { name: 'Filter' }));
    await screen.findByRole('dialog', { name: 'Add filter' });
    expect(await runAxe(document.body)).toEqual([]);
  });
});
