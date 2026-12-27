import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockTasks } from '@/mocks/tasks';
import { freezeClock, open, setupMeetingsWorld } from './harness';

setupMeetingsWorld();

const rowOf = async (text: RegExp) => {
  const table = await screen.findByRole('table');
  const row = await waitFor(() => {
    const found = within(table)
      .getAllByRole('row')
      .find((r) => text.test(r.textContent));
    if (!found) throw new Error('no row');
    return found;
  });
  return within(row);
};

/** Closes Tasks' panel, as a person does once they have decided. */
async function closePeek() {
  await userEvent.keyboard('{Escape}');
  await waitFor(() => {
    expect(screen.queryByRole('dialog')).toBeNull();
  });
}

describe('Meetings stays fresh after Tasks decides a suggestion (CC2b G10.5)', () => {
  it('shows the accepted task in the Action items table and counts one less not yet a task', async () => {
    freezeClock();
    await open('/meetings/actions?owner=all');
    expect(await screen.findByText('4 not yet tasks · 9 in total')).toBeVisible();
    await userEvent.click(
      (await rowOf(/Ask Northwind for a quote/)).getByRole('button', { name: 'Create task' }),
    );
    const drawer = await screen.findByRole('dialog');
    await userEvent.click(await within(drawer).findByRole('button', { name: 'Accept' }));
    await waitFor(() => {
      expect(mockTasks.items.get('T-8')?.status).not.toBe('suggested');
    });
    await closePeek();
    const row = await rowOf(/Ask Northwind for a quote/);
    expect(await row.findByRole('link', { name: /T-8/ })).toBeVisible();
    expect(row.queryByRole('button', { name: 'Create task' })).toBeNull();
    expect(await screen.findByText('3 not yet tasks · 9 in total')).toBeVisible();
  });

  it('shows the dismissed suggestion as dismissed', async () => {
    freezeClock();
    await open('/meetings/actions?owner=all');
    await userEvent.click(
      (await rowOf(/Ask Northwind for a quote/)).getByRole('button', { name: 'Create task' }),
    );
    const drawer = await screen.findByRole('dialog');
    await userEvent.click(await within(drawer).findByRole('button', { name: 'Dismiss' }));
    await waitFor(() => {
      expect(mockTasks.items.get('T-8')?.status).toBe('canceled');
    });
    await closePeek();
    const row = await rowOf(/Ask Northwind for a quote/);
    expect(await row.findByText('Dismissed', { selector: 'span' })).toBeVisible();
    expect(row.queryByRole('button', { name: 'Create task' })).toBeNull();
  });

  it('refreshes the meeting tab and the "N new" count after Accept', async () => {
    freezeClock();
    await open('/meetings/M-41?tab=actions');
    const tab = within(await screen.findByRole('tabpanel', { name: /^Action items/ }));
    expect(await tab.findByText('2 of 5 are tasks')).toBeVisible();
    const nav = await screen.findByRole('link', { name: /^Action items/ });
    expect(await within(nav).findByText('4 new')).toBeVisible();
    const list = await tab.findByRole('list', { name: 'Action items' });
    const ask = within(list)
      .getAllByRole('listitem')
      .find((r) => /Ask Northwind for a quote/.test(r.textContent));
    await userEvent.click(within(ask as HTMLElement).getByRole('button', { name: 'Create task' }));
    const drawer = await screen.findByRole('dialog');
    await userEvent.click(await within(drawer).findByRole('button', { name: 'Accept' }));
    await closePeek();
    expect(await tab.findByText('3 of 5 are tasks')).toBeVisible();
    expect(await within(nav).findByText('3 new')).toBeVisible();
  });
});
