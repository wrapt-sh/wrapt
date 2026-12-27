import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockMeetings } from '@/mocks/meetings';
import { mockTasks } from '@/mocks/tasks';
import { runAxe } from '../axe';
import { open, setupMeetingsWorld, writesTo } from './harness';

setupMeetingsWorld();

const panel = () => screen.findByRole('tabpanel', { name: /^Action items/ });
const list = async () => within(await panel()).findByRole('list', { name: 'Action items' });
const rowOf = async (text: RegExp) => {
  const items = within(await list()).getAllByRole('listitem');
  const row = items.find((r) => text.test(r.textContent));
  if (!row) throw new Error(`no row for ${String(text)}`);
  return within(row);
};
const record = (key: string) => {
  const r = mockMeetings.records.get(key);
  if (!r) throw new Error('fixture');
  return r;
};

describe('the Action items tab (CC2b G9.8, D23)', () => {
  it('says how many of the live items are tasks, leaving out the dismissed one', async () => {
    await open('/meetings/M-41?tab=actions');
    // Six items: one dismissed. Accepted: T-21 and T-22.
    expect(await within(await panel()).findByText('2 of 5 are tasks')).toBeVisible();
  });

  it('shows a row per item with the owner, the due date, the moment and the state', async () => {
    await open('/meetings/M-41?tab=actions');
    const row = await rowOf(/Ask Northwind for a quote/);
    expect(row.getByRole('img', { name: 'Owner: Tom Becker' })).toBeVisible();
    const due = row.getByText('Due Oct 23');
    expect(due).toHaveAttribute('title', 'Said: by Friday');
    const moment = row.getByRole('link', { name: '06:30' });
    expect(moment).toHaveAttribute('href', '/meetings/M-41?tab=transcript&t=390');
    // The button already says it is a suggestion: no state word beside it.
    expect(row.queryByText('Suggested')).toBeNull();
    expect(row.getByRole('button', { name: 'Create task' })).toBeVisible();
  });

  it('opens the transcript at the moment', async () => {
    const { router } = await open('/meetings/M-41?tab=actions');
    await userEvent.click(
      (await rowOf(/Ask Northwind for a quote/)).getByRole('link', { name: '06:30' }),
    );
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ tab: 'transcript', t: 390 });
    });
    expect(await screen.findByRole('tabpanel', { name: /^Transcript/ })).toBeVisible();
  });

  it('shows the task of an accepted item by its title, with its status, and checks the box when done', async () => {
    const task = mockTasks.items.get('T-21');
    if (!task) throw new Error('fixture');
    task.status = 'done';
    await open('/meetings/M-41?tab=actions');
    const done = await rowOf(/Extend the pricing test to 21 days/);
    // The compact chip (mockup `chip(id, true)`): the key and the status glyph, no title, so the
    // row stays one line; the item text beside it already names the task.
    const chip = await done.findByRole('link', { name: /T-21/ });
    expect(chip).toHaveTextContent(/T-21$/);
    expect(chip).not.toHaveTextContent('pricing test');
    expect(within(chip).getByRole('img', { name: 'Done' })).toBeVisible();
    expect(await done.findAllByText('Done')).not.toHaveLength(0);
    expect(done.queryByRole('button', { name: 'Create task' })).toBeNull();
    const open_ = await rowOf(/Write the trial-length test proposal/);
    expect(await open_.findAllByText('In review')).not.toHaveLength(0);
    const boxes = (await list()).querySelectorAll('[data-done]');
    expect(boxes).toHaveLength(1);
    expect(boxes[0]?.closest('li')).toHaveTextContent('Extend the pricing test');
  });

  it('opens the suggested task in Tasks through the shell when "Create task" is pressed', async () => {
    const { router } = await open('/meetings/M-41?tab=actions');
    await userEvent.click(
      (await rowOf(/Ask Northwind for a quote/)).getByRole('button', { name: 'Create task' }),
    );
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ peek: 'T-8', tab: 'actions' });
    });
    // It is Tasks' own panel for a suggestion: accept, dismiss.
    const drawer = await screen.findByRole('dialog');
    expect(await within(drawer).findByRole('button', { name: 'Accept' })).toBeVisible();
    expect(within(drawer).getByRole('button', { name: 'Dismiss' })).toBeVisible();
  });

  it('cannot create a task for a suggestion Tasks does not hold yet', async () => {
    const item = record('M-41').detail.action_items.find((i) => i.task_ref === 'T-8');
    if (!item) throw new Error('fixture');
    item.task_ref = null;
    await open('/meetings/M-41?tab=actions');
    const button = (await rowOf(/Ask Northwind for a quote/)).getByRole('button', {
      name: 'Create task',
    });
    expect(button).toBeDisabled();
  });

  it('shows an item of the other side without a task action', async () => {
    const item = record('M-41').detail.action_items.find((i) => i.task_ref === 'T-8');
    if (!item) throw new Error('fixture');
    item.owner_side = 'external';
    await open('/meetings/M-41?tab=actions');
    const row = await rowOf(/Ask Northwind for a quote/);
    expect(row.queryByRole('button', { name: 'Create task' })).toBeNull();
  });

  it('keeps the dismissed item, muted, at the end', async () => {
    await open('/meetings/M-41?tab=actions');
    const rows = within(await list()).getAllByRole('listitem');
    const last = rows[rows.length - 1];
    expect(last).toHaveAttribute('data-state', 'dismissed');
    expect(last).toHaveTextContent('Share the pricing test readout with the board');
    expect(last).toHaveTextContent('Dismissed');
    expect(within(last as HTMLElement).queryByRole('button')).toBeNull();
  });

  it('marks the items of a private meeting with a lock', async () => {
    record('M-41').detail.private = true;
    await open('/meetings/M-41?tab=actions');
    const rows = within(await list()).getAllByRole('listitem');
    expect(rows).toHaveLength(6);
    for (const row of rows)
      expect(within(row).getByRole('img', { name: 'Private meeting' })).toBeVisible();
  });

  it('shows no lock on a standard meeting', async () => {
    await open('/meetings/M-41?tab=actions');
    await list();
    expect(within(await panel()).queryByRole('img', { name: 'Private meeting' })).toBeNull();
  });

  it('accepts all for the owner with the version, then shows the items as tasks', async () => {
    await open('/meetings/M-41?tab=actions');
    const view = within(await panel());
    await userEvent.click(await view.findByRole('button', { name: 'Accept all' }));
    await waitFor(() => {
      expect(writesTo(':acceptAll')).toHaveLength(1);
    });
    expect(writesTo(':acceptAll')[0]?.ifMatch).toMatch(/^"\d+"$/);
    // The unedited suggestion became a task; the edited one stays for the person.
    const asked = await rowOf(/Ask Northwind for a quote/);
    expect(await asked.findByRole('link', { name: /T-8/ })).toBeVisible();
    expect(asked.queryByRole('button', { name: 'Create task' })).toBeNull();
    const edited = await rowOf(/Finish the webinar landing page/);
    expect(edited.getByRole('button', { name: 'Create task' })).toBeVisible();
    expect(view.getByRole('button', { name: 'Accept all' })).toBeVisible();
  });

  it('offers no Accept all to someone who is not the owner, nor when nothing waits', async () => {
    await open('/meetings/M-41?tab=actions', { user: 1 });
    await list();
    expect(within(await panel()).queryByRole('button', { name: 'Accept all' })).toBeNull();
  });

  it('hides Accept all when no suggestion waits', async () => {
    for (const item of record('M-41').detail.action_items) {
      if (item.state === 'suggested') item.state = 'dismissed';
    }
    await open('/meetings/M-41?tab=actions');
    await list();
    expect(within(await panel()).queryByRole('button', { name: 'Accept all' })).toBeNull();
  });

  it('says there are none when there are none', async () => {
    record('M-41').detail.action_items = [];
    await open('/meetings/M-41?tab=actions');
    expect(await within(await panel()).findByText('No action items.')).toBeVisible();
    expect(within(await panel()).getByText('0 of 0 are tasks')).toBeVisible();
  });

  it('has no accessibility violations', async () => {
    const { container } = await open('/meetings/M-41?tab=actions');
    await rowOf(/Ask Northwind for a quote/);
    expect(await runAxe(container)).toEqual([]);
  });
});
