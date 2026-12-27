import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { mockMeetings } from '@/mocks/meetings';
import { runAxe } from '../axe';
import { freezeClock, open, server, setupMeetingsWorld } from './harness';

setupMeetingsWorld();

const TOM = { user: 1 };
const panel = () => screen.findByRole('region', { name: 'Action items from recorded calls' });
const table = async () => within(await panel()).findByRole('table');
const bodyRows = async () =>
  within(await table())
    .getAllByRole('row')
    .slice(1);
const rowOf = async (text: RegExp) => {
  await table();
  const row = (await bodyRows()).find((r) => text.test(r.textContent));
  if (!row) throw new Error(`no row for ${String(text)}`);
  return within(row);
};
const record = (key: string) => {
  const r = mockMeetings.records.get(key);
  if (!r) throw new Error('fixture');
  return r;
};

describe('the Action items table (CC2b G10.1, D23)', () => {
  it('shows the mockup panel with its columns, and the count of what is not a task yet', async () => {
    freezeClock();
    await open('/meetings/actions?owner=all');
    const view = within(await panel());
    expect(view.getByRole('heading', { name: 'Action items from recorded calls' })).toBeVisible();
    const headers = within(await table())
      .getAllByRole('columnheader')
      .map((h) => h.textContent);
    expect(headers).toEqual(['State', 'Action item', 'Owner', 'From', 'Task']);
    // M-41: two suggested; M-48: one; M-40: one that is external and suggested, which counts too.
    expect((await view.findByText(/not yet tasks/)).textContent).toBe(
      '4 not yet tasks · 9 in total',
    );
  });

  it('lists the ones that are not tasks yet first', async () => {
    freezeClock();
    await open('/meetings/actions?owner=all');
    const rows = await bodyRows();
    const states = rows.map(
      (r) => within(r).queryByRole('img', { name: 'Not a task yet' }) !== null,
    );
    expect(states.slice(0, 4)).toEqual([true, true, true, true]);
    expect(states.slice(4).some(Boolean)).toBe(false);
  });

  it('shows only my items by default, and everyone with the chip, kept in the URL', async () => {
    const { router } = await open('/meetings/actions', TOM);
    expect(await rowOf(/Ask Northwind for a quote/)).toBeTruthy();
    expect((await bodyRows()).some((r) => /Extend the pricing test/.test(r.textContent))).toBe(
      false,
    );
    const group = within(await screen.findByRole('group', { name: 'Whose items' }));
    expect(group.getByRole('button', { name: 'Mine' })).toHaveAttribute('aria-pressed', 'true');
    await userEvent.click(group.getByRole('button', { name: 'Everyone' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ owner: 'all' });
    });
    expect(await rowOf(/Extend the pricing test/)).toBeTruthy();
    await userEvent.click(group.getByRole('button', { name: 'Mine' }));
    await waitFor(() => {
      expect((router.state.location.search as { owner?: string }).owner).toBeUndefined();
    });
  });

  it('filters by Not yet tasks, Tasks and All, kept in the URL', async () => {
    const { router } = await open('/meetings/actions?owner=all');
    const group = within(await screen.findByRole('group', { name: 'Kind of item' }));
    await userEvent.click(group.getByRole('button', { name: 'Tasks' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ state: 'accepted' });
    });
    await waitFor(async () => {
      const texts = (await bodyRows()).map((r) => r.textContent);
      expect(texts.length).toBe(3);
    });
    expect(
      (await bodyRows()).every((r) => !within(r).queryByRole('img', { name: 'Not a task yet' })),
    ).toBe(true);
    await userEvent.click(group.getByRole('button', { name: 'Not yet tasks' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ state: 'suggested' });
    });
    await waitFor(async () => {
      expect((await bodyRows()).length).toBe(4);
    });
    await userEvent.click(group.getByRole('button', { name: 'All' }));
    await waitFor(() => {
      expect((router.state.location.search as { state?: string }).state).toBeUndefined();
    });
  });

  it('shows the meeting by its title with the day, and the owner by name', async () => {
    freezeClock();
    await open('/meetings/actions?owner=all');
    const row = await rowOf(/Draft the Northwind dashboard/);
    const from = await row.findByRole('link', { name: /Weekly planning/ });
    expect(from).toHaveTextContent('Weekly planning');
    expect(row.getByText('Today')).toBeVisible();
    expect(row.getByRole('img', { name: 'Owner: Tom Becker' })).toBeVisible();
    const older = await rowOf(/Send Northwind a draft/);
    expect(older.getByText('Oct 16')).toBeVisible();
  });

  it('shows the task of an item by its title with where it stands', async () => {
    freezeClock();
    await open('/meetings/actions?owner=all');
    const row = await rowOf(/Extend the pricing test/);
    const chip = await row.findByRole('link', { name: /T-21/ });
    expect(chip).toHaveTextContent(/^T-21$/);
    expect(await row.findByText('In progress', { selector: 'span' })).toBeVisible();
    expect(row.queryByRole('button', { name: 'Create task' })).toBeNull();
    expect(await row.findByRole('img', { name: 'In progress' })).toBeVisible();
  });

  it('opens the suggested task in Tasks through the shell when "Create task" is pressed', async () => {
    freezeClock();
    const { router } = await open('/meetings/actions?owner=all');
    await userEvent.click(
      (await rowOf(/Ask Northwind for a quote/)).getByRole('button', { name: 'Create task' }),
    );
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ peek: 'T-8' });
    });
    const drawer = await screen.findByRole('dialog');
    expect(await within(drawer).findByRole('button', { name: 'Accept' })).toBeVisible();
  });

  it('offers no task action for what the other side committed to', async () => {
    freezeClock();
    await open('/meetings/actions?owner=all');
    const row = await rowOf(/Review the case study text with Northwind/);
    expect(row.queryByRole('button', { name: 'Create task' })).toBeNull();
  });

  it('marks the items of a private meeting with a lock', async () => {
    freezeClock();
    record('M-48').detail.private = true;
    await open('/meetings/actions?owner=all');
    const row = await rowOf(/Draft the Northwind dashboard/);
    expect(await row.findByRole('img', { name: 'Private meeting' })).toBeVisible();
    const other = await rowOf(/Send Northwind a draft/);
    expect(other.queryByRole('img', { name: 'Private meeting' })).toBeNull();
  });

  it('locks the items of a private meeting that is not in the first page of the list (CC2b G10b.3)', async () => {
    freezeClock();
    record('M-48').detail.private = true;
    // The list page the table might have borrowed the lock from holds no meeting at all.
    server.use(
      http.get('/api/v1/meetings', () => HttpResponse.json({ items: [], next_cursor: null })),
    );
    await open('/meetings/actions?owner=all');
    const row = await rowOf(/Draft the Northwind dashboard/);
    expect(await row.findByRole('img', { name: 'Private meeting' })).toBeVisible();
    const other = await rowOf(/Send Northwind a draft/);
    expect(other.queryByRole('img', { name: 'Private meeting' })).toBeNull();
  });

  it('says quietly that there are none', async () => {
    freezeClock();
    // Maya owns no item.
    await open('/meetings/actions');
    expect(await within(await panel()).findByText('No action items.')).toBeVisible();
  });

  it('says so, and retries, when the items cannot be read', async () => {
    server.use(
      http.get('/api/v1/meetings/action-items', () =>
        HttpResponse.json({ code: 'internal', title: 'Down' }, { status: 500 }),
      ),
    );
    await open('/meetings/actions');
    expect(await screen.findByText('Could not load the action items.')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Try again' })).toBeVisible();
  });

  it('has no accessibility violations', async () => {
    freezeClock();
    const { container } = await open('/meetings/actions?owner=all');
    await rowOf(/Extend the pricing test/);
    expect(await runAxe(container)).toEqual([]);
  });
});
