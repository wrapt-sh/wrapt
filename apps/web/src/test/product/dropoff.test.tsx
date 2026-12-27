import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { runAxe } from '../axe';
import { open, server, setupProductWorld } from './harness';

const downloads = vi.hoisted(() => ({ files: [] as { blob: Blob; name: string }[] }));
vi.mock('@/shell/download', () => ({
  downloadBlob: (blob: Blob, name: string) => {
    downloads.files.push({ blob, name });
  },
}));

setupProductWorld();

afterEach(() => {
  server.events.removeAllListeners();
  downloads.files.length = 0;
});

/** The `dropoff` units asked for, per request. */
function dropoffUnits(): string[] {
  const units: string[] = [];
  server.events.on('request:start', ({ request }) => {
    const url = new URL(request.url);
    if (request.method !== 'POST' || url.pathname !== '/api/v1/analytics:query') return;
    void request
      .clone()
      .json()
      .then((b: { dropoff?: unknown; unit?: string }) => {
        if (b.dropoff) units.push(b.unit ?? '');
      });
  });
  return units;
}

async function openStep() {
  const user = userEvent.setup();
  const view = await open('/product/funnels');
  await user.click(await screen.findByRole('button', { name: 'Repo connected: who dropped off' }));
  const drawer = await screen.findByRole('dialog', { name: 'Dropped off after Repo connected' });
  return { user, drawer: within(drawer), view };
}

describe('Funnel drop-off lists (DT6b I5b, PA-FR-32)', () => {
  it('lists the workspaces and, with dc:analytics.pii, the users of a step', async () => {
    const units = dropoffUnits();
    const { view, drawer } = await openStep();
    const accounts = within(await drawer.findByRole('region', { name: 'Workspaces' }));
    expect(await accounts.findByText('Northwind Labs')).toBeVisible();
    // 868 reached the step, 702 went on: 166 stopped there, 12 are shown.
    expect(accounts.getByText('12 of 166 workspaces')).toBeVisible();
    const users = within(await drawer.findByRole('region', { name: 'Users' }));
    expect(await users.findByText('Ada Berg')).toBeVisible();
    expect(view.router.state.location.search).toMatchObject({ dropoff: 2 });
    await waitFor(() => {
      expect([...units].sort()).toEqual(['account', 'user']);
    });
  });

  it('lists only the workspaces without dc:analytics.pii, and never asks for users', async () => {
    const units = dropoffUnits();
    // Tom is a member with no data classes.
    const user = userEvent.setup();
    await open('/product/funnels', { user: 1 });
    await user.click(
      await screen.findByRole('button', { name: 'Repo connected: who dropped off' }),
    );
    const drawer = within(
      await screen.findByRole('dialog', { name: 'Dropped off after Repo connected' }),
    );
    expect(await drawer.findByText('Northwind Labs')).toBeVisible();
    expect(drawer.queryByRole('region', { name: 'Users' })).toBeNull();
    expect(drawer.queryByText('Ada Berg')).toBeNull();
    await waitFor(() => {
      expect(units).toEqual(['account']);
    });
  });

  it('opens the timeline of a user from the Users list and goes back (PA-FR-51)', async () => {
    const { user, view } = await openStep();
    await user.click(await screen.findByRole('button', { name: 'Timeline of Ada Berg' }));
    const timeline = within(await screen.findByRole('dialog', { name: 'Timeline of Ada Berg' }));
    expect(view.router.state.location.search).toMatchObject({ dropoff: 2, uname: 'Ada Berg' });
    expect(await timeline.findAllByText('import_started')).not.toHaveLength(0);
    await user.click(timeline.getByRole('button', { name: 'Back' }));
    await screen.findByRole('dialog', { name: 'Dropped off after Repo connected' });
    expect(view.router.state.location.search).not.toHaveProperty('user');
  });

  it('exports each list as CSV', async () => {
    const { user, drawer } = await openStep();
    const accounts = within(await drawer.findByRole('region', { name: 'Workspaces' }));
    await accounts.findByText('Northwind Labs');
    await user.click(accounts.getByRole('button', { name: 'Export CSV' }));
    expect(downloads.files[0]?.name).toBe('funnel-dropoff-workspaces-step-2.csv');
    const text = await downloads.files[0]?.blob.text();
    expect(text?.split('\r\n').slice(0, 3)).toEqual([
      'Workspace',
      'Northwind Labs',
      'Birchwood Systems',
    ]);
  });

  it('closes with Escape and leaves the URL clean; the last step has no list', async () => {
    const { user, view } = await openStep();
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(view.router.state.location.search).not.toHaveProperty('dropoff');
    });
    expect(screen.queryByRole('button', { name: /Teammate invited: who dropped off/ })).toBeNull();
  });

  it('has no axe violations with the drawer open', async () => {
    const { drawer } = await openStep();
    await drawer.findByText('Ada Berg');
    expect(await runAxe(document.body)).toEqual([]);
  });
});
