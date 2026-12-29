import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockCrm } from '@/mocks/crm';
import { mockTasks } from '@/mocks/tasks';
import { FEATURES, open, queryClient, setupCrmWorld, writesTo } from './harness';

// The task chip resolves its title through the Tasks module, which the viewer must see.
FEATURES.push('tasks.enabled');
setupCrmWorld();

const region = (name: string) => screen.getByRole('region', { name, hidden: true });
const namesIn = (column: string) =>
  within(region(column))
    .queryAllByRole('group', { hidden: true })
    .map((g) => g.getAttribute('aria-label'));

async function board() {
  const view = await open('/crm');
  await screen.findByRole('group', { name: 'Kestrel Robotics' });
  return view;
}

describe('polish (a): n and c on the board focus what they are for', { timeout: 20_000 }, () => {
  it('n opens the card with the next-action control focused', async () => {
    await board();
    await userEvent.keyboard('j');
    await userEvent.keyboard('n');
    const drawer = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
    const change = await drawer.findByRole('button', { name: /^Next action: Meeting/ });
    await waitFor(() => {
      expect(change).toHaveFocus();
    });
  });

  it('n on a card without a next action focuses "Set next action"', async () => {
    await board();
    await userEvent.keyboard('jj');
    await userEvent.keyboard('n');
    const drawer = within(await screen.findByRole('dialog', { name: 'Tessellate AI' }));
    const add = await drawer.findByRole('button', { name: 'Next action: Set next action' });
    await waitFor(() => {
      expect(add).toHaveFocus();
    });
  });

  it('c opens the card with the comment composer focused', async () => {
    await board();
    await userEvent.keyboard('j');
    await userEvent.keyboard('c');
    const dialog = await screen.findByRole('dialog', { name: 'Kestrel Robotics' });
    await waitFor(() => {
      const focused = document.activeElement;
      expect(focused).not.toBeNull();
      expect(dialog.contains(focused)).toBe(true);
      expect(
        focused?.closest('[aria-label="Comment"], [aria-labelledby*="-label"]'),
      ).not.toBeNull();
    });
  });

  it('a plain open does not steal the focus for either', async () => {
    await board();
    await userEvent.keyboard('j');
    await userEvent.keyboard('{Enter}');
    const drawer = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
    const change = await drawer.findByRole('button', { name: /^Next action: Meeting/ });
    expect(change).not.toHaveFocus();
  });
});

describe('polish (b): Show more survives a refetch', { timeout: 20_000 }, () => {
  it('keeps the loaded pages when the board is read again', async () => {
    mockCrm.boardLimit = 1;
    await board();
    expect(namesIn('Inbound')).toEqual(['Kestrel Robotics']);
    mockCrm.boardLimit = 50;
    await userEvent.click(within(region('Inbound')).getByRole('button', { name: 'Show more' }));
    await waitFor(() => {
      expect(namesIn('Inbound')).toEqual(['Kestrel Robotics', 'Tessellate AI', 'Driftwood CMS']);
    });
    mockCrm.boardLimit = 1;
    await queryClient.invalidateQueries();
    await waitFor(() => {
      expect(queryClient.isFetching()).toBe(0);
    });
    await new Promise((r) => setTimeout(r, 100));
    expect(namesIn('Inbound')).toEqual(['Kestrel Robotics', 'Tessellate AI', 'Driftwood CMS']);
  });

  it('shows the change that caused the refetch in the loaded pages', async () => {
    mockCrm.boardLimit = 1;
    await board();
    mockCrm.boardLimit = 50;
    await userEvent.click(within(region('Inbound')).getByRole('button', { name: 'Show more' }));
    await waitFor(() => {
      expect(namesIn('Inbound')).toHaveLength(3);
    });
    // Another person moves a card that sits on the second page.
    const moved = mockCrm.deals.find((d) => d.company === 'C-2');
    if (!moved) throw new Error('no deal');
    moved.stage = 'demo';
    mockCrm.boardLimit = 1;
    await queryClient.invalidateQueries();
    await waitFor(() => {
      expect(namesIn('Inbound')).toEqual(['Kestrel Robotics', 'Driftwood CMS']);
    });
  });

  it('starts over when the filter changes', async () => {
    mockCrm.boardLimit = 1;
    await board();
    mockCrm.boardLimit = 50;
    await userEvent.click(within(region('Inbound')).getByRole('button', { name: 'Show more' }));
    await waitFor(() => {
      expect(namesIn('Inbound')).toHaveLength(3);
    });
    mockCrm.boardLimit = 1;
    await userEvent.keyboard('/');
    await waitFor(() => {
      expect(screen.getByRole('searchbox', { name: 'Filter companies' })).toHaveFocus();
    });
    await userEvent.keyboard('Kestrel');
    await waitFor(() => {
      expect(namesIn('Inbound')).toEqual(['Kestrel Robotics']);
    });
  });
});

describe('polish (c): next-action tasks exist in the Tasks mock', { timeout: 20_000 }, () => {
  it('names the task of every fixture next action', async () => {
    for (const deal of mockCrm.deals) {
      const key = deal.next_action?.task_key;
      if (!key) continue;
      expect(mockTasks.items.get(key)?.type, key).toBe('sales');
    }
    await open('/crm?peek=C-1');
    const drawer = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
    expect(
      await drawer.findByRole('link', { name: /Meeting with Kestrel Robotics/ }),
    ).toBeVisible();
  });

  it('Mark done completes the task and clears the next action in the CRM', async () => {
    const user = userEvent.setup();
    await open('/crm?peek=C-1');
    const drawer = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
    await user.click(await drawer.findByRole('button', { name: /^Next action: Meeting/ }));
    await user.click(await screen.findByRole('option', { name: 'Mark done' }));
    await waitFor(() => {
      expect(mockTasks.items.get('T-401')?.status).toBe('done');
    });
    expect(
      await drawer.findByRole('button', { name: 'Next action: Set next action' }),
    ).toBeVisible();
    const deal = mockCrm.deals.find((d) => d.company === 'C-1');
    expect(deal?.next_action).toBeNull();
    expect(writesTo(':setNextAction')).toHaveLength(0);
  });
});

describe('polish (d): the Next action property reads like the mockup', { timeout: 20_000 }, () => {
  it('is red when overdue and shows the task as a chip after the value', async () => {
    await open('/crm?peek=C-1');
    const drawer = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
    const value = await drawer.findByRole('button', {
      name: /^Next action: Meeting · .*Oct 21, overdue$/,
    });
    expect(value).toHaveClass('text-bad-ink');
    const chip = await drawer.findByRole('link', { name: /Meeting with Kestrel Robotics/ });
    expect(value.compareDocumentPosition(chip) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });
});
