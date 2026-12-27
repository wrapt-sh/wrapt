import {
  fireEvent,
  screen,
  waitFor,
  within,
  type BoundFunctions,
  type queries,
} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { takeNotifications } from '@/data/notify';
import { mockCrm } from '@/mocks/crm';
import { mockTasks } from '@/mocks/tasks';
import { FEATURES, open, server, setupCrmWorld, writesTo } from './harness';

// The task chip resolves its title through the Tasks module, which the viewer must see.
FEATURES.push('tasks.enabled');
setupCrmWorld();

/** The day `offset` days from today, as the control writes it (local calendar date). */
const inDays = (offset: number): string => {
  const d = new Date();
  d.setDate(d.getDate() + offset);
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${String(d.getFullYear())}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
};

const dealOf = (company: string) => {
  const found = mockCrm.deals.find((d) => d.company === company);
  if (!found) throw new Error(`no deal of ${company}`);
  return found;
};

const nextAction = (drawer: BoundFunctions<typeof queries>, text: string | RegExp) =>
  drawer.findByRole('button', {
    name: typeof text === 'string' ? `Next action: ${text}` : text,
  });

describe('Next action property (ADR-0086)', { timeout: 20_000 }, () => {
  it('shows an overdue action in red with its kind and day, and the task as a chip', async () => {
    await open('/crm?peek=C-1');
    const drawer = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
    const row = await nextAction(drawer, /^Next action: Meeting · .*Oct 21, overdue$/);
    expect(row).toHaveClass('text-bad-ink');
    expect(row).toBeEnabled();
    expect(
      await drawer.findByRole('link', { name: /Meeting with Kestrel Robotics/ }),
    ).toBeVisible();
  });

  it('creates the task in one pick: a kind and a day from the list', async () => {
    const user = userEvent.setup();
    await open('/crm?peek=C-2');
    const drawer = within(await screen.findByRole('dialog', { name: 'Tessellate AI' }));
    await user.click(await nextAction(drawer, 'Set next action'));
    await user.click(await screen.findByRole('option', { name: 'Follow-up · Tomorrow' }));
    await waitFor(() => {
      expect(writesTo(':setNextAction')).toHaveLength(1);
    });
    const sent = writesTo(':setNextAction')[0]?.body as Record<string, unknown>;
    expect(sent).toMatchObject({ kind: 'follow_up', due: inDays(1) });
    expect(typeof sent['request_id']).toBe('string');
    expect(await nextAction(drawer, /^Next action: Follow-up · Tomorrow$/)).toBeVisible();
    // The task is shown as a chip by name, never as a bare id.
    expect(await drawer.findByRole('link', { name: /Follow up with Tessellate AI/ })).toBeVisible();
  });

  it('updates the existing action instead of adding one', async () => {
    const user = userEvent.setup();
    await open('/crm?peek=C-1');
    const drawer = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
    await user.click(await nextAction(drawer, /^Next action: Meeting/));
    await user.click(await screen.findByRole('option', { name: 'Follow-up · In 3 days' }));
    await waitFor(() => {
      expect(writesTo(':setNextAction')).toHaveLength(1);
    });
    expect(writesTo(':setNextAction')[0]?.body).toMatchObject({
      kind: 'follow_up',
      due: inDays(3),
    });
    // One action per deal: the mock keeps the task and moves the date.
    expect(dealOf('C-1').next_action?.task_key).toBe('T-401');
    const row = await nextAction(drawer, /^Next action: Follow-up · /);
    expect(row).not.toHaveTextContent(/overdue/);
  });

  it('Mark done completes the task through Tasks and offers a new action', async () => {
    const user = userEvent.setup();
    await open('/crm?peek=C-2');
    const drawer = within(await screen.findByRole('dialog', { name: 'Tessellate AI' }));
    await user.click(await nextAction(drawer, 'Set next action'));
    await user.click(await screen.findByRole('option', { name: 'Meeting · Tomorrow' }));
    await user.click(await nextAction(drawer, /^Next action: Meeting · Tomorrow$/));
    const taskKey = dealOf('C-2').next_action?.task_key ?? '';
    expect(taskKey).toMatch(/^T-\d+$/);
    await user.click(await screen.findByRole('option', { name: 'Mark done' }));
    await waitFor(() => {
      expect(mockTasks.items.get(taskKey)?.status).toBe('done');
    });
    expect(await nextAction(drawer, 'Set next action')).toBeVisible();
  });

  it('is not offered on a closed deal', async () => {
    const lost = mockCrm.deals.find((d) => d.stage === 'lost');
    if (!lost) throw new Error('no lost deal');
    await open(`/crm?peek=${lost.key}`);
    const drawer = within(await screen.findByRole('dialog', { name: 'Orbital Freight' }));
    expect(await nextAction(drawer, /^Next action: /)).toBeDisabled();
  });

  it('tells a failure in a notification and keeps the row usable', async () => {
    const user = userEvent.setup();
    await open('/crm?peek=C-2');
    const drawer = within(await screen.findByRole('dialog', { name: 'Tessellate AI' }));
    server.use(
      http.post('/api/v1/deals/:key\\:setNextAction', () =>
        HttpResponse.json(
          {
            type: 'https://wrapt.example/problems/validation_failed',
            title: 'The date is not allowed.',
            status: 422,
            code: 'validation_failed',
          },
          { status: 422, headers: { 'Content-Type': 'application/problem+json' } },
        ),
      ),
    );
    await user.click(await nextAction(drawer, 'Set next action'));
    await user.click(await screen.findByRole('option', { name: 'Meeting · Tomorrow' }));
    const told: string[] = [];
    await waitFor(() => {
      told.push(...takeNotifications().map((n) => n.title));
      expect(told).toContain('Could not change the next action of Tessellate AI');
    });
    expect(await nextAction(drawer, 'Set next action')).toBeEnabled();
  });

  it('sets any day with a kind from "Pick a date…"', async () => {
    const user = userEvent.setup();
    await open('/crm?peek=C-2');
    const drawer = within(await screen.findByRole('dialog', { name: 'Tessellate AI' }));
    await user.click(await nextAction(drawer, 'Set next action'));
    await user.click(await screen.findByRole('option', { name: 'Pick a date…' }));
    const form = await screen.findByRole('form', { name: 'Pick a date' });
    await user.click(within(form).getByRole('radio', { name: 'Meeting' }));
    fireEvent.change(within(form).getByLabelText('Date'), { target: { value: inDays(20) } });
    await user.click(within(form).getByRole('button', { name: 'Set' }));
    await waitFor(() => {
      expect(writesTo(':setNextAction')).toHaveLength(1);
    });
    expect(writesTo(':setNextAction')[0]?.body).toMatchObject({ kind: 'meeting', due: inDays(20) });
  });

  it('blocks a second pick while one is in flight, and a retry of the same pick keeps its request id', async () => {
    const user = userEvent.setup();
    await open('/crm?peek=C-2');
    const drawer = within(await screen.findByRole('dialog', { name: 'Tessellate AI' }));
    const ids: unknown[] = [];
    let release: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.post('/api/v1/deals/:key\\:setNextAction', async ({ request }) => {
        ids.push(((await request.json()) as { request_id: unknown }).request_id);
        await gate;
        return HttpResponse.json(
          {
            type: 'https://wrapt.example/problems/validation_failed',
            title: 'Try again.',
            status: 422,
            code: 'validation_failed',
          },
          { status: 422, headers: { 'Content-Type': 'application/problem+json' } },
        );
      }),
    );
    await user.click(await nextAction(drawer, 'Set next action'));
    await user.click(await screen.findByRole('option', { name: 'Meeting · Tomorrow' }));
    await waitFor(() => {
      expect(ids).toHaveLength(1);
    });
    expect(await nextAction(drawer, 'Set next action')).toBeDisabled();
    release();
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Next action: Set next action' })).toBeEnabled();
    });
    await user.click(await nextAction(drawer, 'Set next action'));
    await user.click(await screen.findByRole('option', { name: 'Meeting · Tomorrow' }));
    await waitFor(() => {
      expect(ids).toHaveLength(2);
    });
    expect(ids[1]).toBe(ids[0]);
  });
});
