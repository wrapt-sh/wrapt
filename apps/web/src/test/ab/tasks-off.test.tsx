import { screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { open, server, setupAbWorld } from './harness';

// The install state of Tasks (PL7): modules read it through the SDK hook.
const plugins = vi.hoisted(() => ({ tasks: false }));
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  usePluginEnabled: (plugin: string) => (plugin === 'tasks' ? plugins.tasks : true),
}));

setupAbWorld();

const asked: string[] = [];
server.events.on('request:start', ({ request }) => {
  asked.push(new URL(request.url).pathname);
});
afterEach(() => {
  asked.length = 0;
  plugins.tasks = false;
});

describe('New A/B test modal with Tasks off (PL7)', () => {
  it('opens without reading the task list', async () => {
    await open('/ab?new=1');
    const dialog = await screen.findByRole('dialog', { name: 'New A/B test' });
    expect(dialog).toBeVisible();
    // Wait for the other lists the modal reads, so a task read would have gone out by now.
    await screen.findByLabelText('Name');
    expect(asked.filter((path) => path.startsWith('/api/v1/tasks'))).toEqual([]);
  });

  it('reads the task list while Tasks is enabled', async () => {
    plugins.tasks = true;
    await open('/ab?new=1');
    await screen.findByRole('option', { name: /^T-2 / });
    expect(asked).toContain('/api/v1/tasks');
  });
});

describe('A/B detail with Tasks off (PL7)', () => {
  const pane = async (key: string) => {
    await open(`/ab/${key}`);
    return waitFor(() => {
      const found = document.querySelector<HTMLElement>(`[data-ab-detail="${key}"]`);
      if (!found) throw new Error('the detail pane is not there yet');
      return found;
    });
  };
  const taskLinks = (root: HTMLElement) =>
    root.querySelectorAll('a[href*="/r/T-"], a[href^="/tasks"]');

  it('shows the origin task as plain text, not a link', async () => {
    const detail = await pane('AB-14');
    const proposed = within(detail).getByText('Proposed in').parentElement as HTMLElement;
    expect(within(proposed).getByText(/Test annual billing as the pricing default/)).toBeVisible();
    expect(taskLinks(proposed)).toHaveLength(0);
    expect(within(proposed).queryByRole('link')).toBeNull();
  });

  it('links no task anywhere in the pane', async () => {
    const detail = await pane('AB-14');
    await within(detail).findByText('Proposed in');
    expect(taskLinks(detail)).toHaveLength(0);
  });

  it('links the origin task while Tasks is enabled', async () => {
    plugins.tasks = true;
    const detail = await pane('AB-14');
    const proposed = within(detail).getByText('Proposed in').parentElement as HTMLElement;
    expect(within(proposed).getByRole('link')).toBeVisible();
  });
});
