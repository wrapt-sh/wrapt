import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockAb } from '@/mocks/ab';
import { mockTasks } from '@/mocks/tasks';
import { open, setupAbWorld } from './harness';

setupAbWorld();

const FEATURES = ['ab.enabled', 'tasks.enabled'];

function taskOfType(key: string, type: string) {
  const task = mockTasks.items.get(key);
  if (!task) throw new Error(`Missing task ${key}`);
  task.type = type;
}

/** Points AB-14 (running, has a result) at the task. */
function proposeIn(key: string) {
  const f = mockAb.fixtures.find((x) => x.experiment.key === 'AB-14');
  if (!f) throw new Error('Missing AB-14');
  f.experiment.origin_task = { key, title: 'Task', status: 'In progress' };
}

describe('Task drawer A/B test section (DT10b B5, mockup drawerTask)', { timeout: 20_000 }, () => {
  it('shows the test with its status pill and lift, linking to the test', async () => {
    taskOfType('T-2', 'ab');
    proposeIn('T-2');
    await open('/tasks?peek=T-2', { user: 0, features: FEATURES });
    const drawer = await screen.findByRole('dialog');
    const section = await waitFor(() => {
      const el = within(drawer).getByRole('region', { name: 'A/B test' });
      return el;
    });
    const link = await within(section).findByRole('link', { name: /AB-14/ });
    expect(link).toHaveAttribute('href', '/ab/AB-14');
    expect(within(link).getByText('Running')).toBeVisible();
    expect(link.textContent).toMatch(/[+-]\d/);
    expect(within(section).queryByRole('link', { name: 'Set up the A/B test' })).toBeNull();
    expect(mockAb.reads.some((r) => r.get('origin_task') === 'T-2')).toBe(true);
  });

  it('offers "Set up the A/B test" on an ab task without a test, opening the prefilled modal', async () => {
    taskOfType('T-2', 'ab');
    const user = userEvent.setup();
    const { router } = await open('/tasks?peek=T-2', { user: 0, features: FEATURES });
    const drawer = await screen.findByRole('dialog');
    await user.click(await within(drawer).findByRole('link', { name: 'Set up the A/B test' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/ab');
    });
    expect(router.state.location.search).toMatchObject({ new: 1, task: 'T-2' });
    const dialog = await screen.findByRole('dialog', { name: 'New A/B test' });
    await waitFor(() => {
      expect(within(dialog).getByLabelText('Proposed in task')).toHaveValue('T-2');
    });
    expect(within(dialog).getByLabelText('Name')).toHaveValue(mockTasks.items.get('T-2')?.title);
  });

  it('shows nothing for a task that is not an ab task and has no test', async () => {
    taskOfType('T-2', 'dev');
    await open('/tasks?peek=T-2', { user: 0, features: FEATURES });
    const drawer = await screen.findByRole('dialog');
    await within(drawer).findByRole('region', { name: 'Links' });
    await waitFor(() => {
      expect(within(drawer).queryByRole('status', { name: 'Loading source' })).toBeNull();
    });
    expect(within(drawer).queryByRole('region', { name: 'A/B test' })).toBeNull();
    expect(within(drawer).queryByRole('link', { name: 'Set up the A/B test' })).toBeNull();
  });

  it('shows the test chip on the task card of an ab task', async () => {
    taskOfType('T-2', 'ab');
    proposeIn('T-2');
    await open('/tasks?view=board', { user: 0, features: FEATURES });
    const card = await waitFor(() => {
      const el = document.querySelector<HTMLElement>('[data-task-key="T-2"]');
      if (!el) throw new Error('card not shown');
      return el;
    });
    expect(await within(card).findByText('AB-14')).toBeVisible();
  });

  it('shows no A/B section when the module is off for the viewer', async () => {
    taskOfType('T-2', 'ab');
    await open('/tasks?peek=T-2', { user: 0, features: ['tasks.enabled'] });
    const drawer = await screen.findByRole('dialog');
    await within(drawer).findByRole('region', { name: 'Links' });
    await waitFor(() => {
      expect(within(drawer).queryByRole('status', { name: 'Loading source' })).toBeNull();
    });
    expect(within(drawer).queryByRole('region', { name: 'A/B test' })).toBeNull();
  });
});
