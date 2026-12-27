import { screen, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { resetMockPlugins, setMockPluginState } from '@/mocks/plugins';
import { open, server, setupCrmWorld } from './harness';

/*
 * CRM draws no link to Notes and asks Notes for nothing while Notes is not enabled (PL7 Notes,
 * T6): the drawer's New note and Attach a page, the timeline's Notes filter.
 */
setupCrmWorld();

let notesRequests: string[] = [];
beforeEach(() => {
  notesRequests = [];
  server.events.on('request:start', ({ request }) => {
    const { pathname } = new URL(request.url);
    if (pathname.startsWith('/api/v1/notes')) notesRequests.push(`${request.method} ${pathname}`);
  });
});
afterEach(() => {
  server.events.removeAllListeners();
  resetMockPlugins();
});

const tasksAndNotes = async () => {
  const drawer = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
  return within(await drawer.findByRole('region', { name: 'Tasks and notes' }));
};

describe('the company drawer', () => {
  it('links to Notes while Notes is enabled', async () => {
    await open('/crm?peek=C-1');
    const links = await tasksAndNotes();
    expect(await links.findByRole('link', { name: 'New note' })).toBeVisible();
    expect(links.getByRole('link', { name: 'Attach a page' })).toBeVisible();
  });

  it.each(['disabled', 'maintenance', 'purged'] as const)(
    'has no New note and no Attach a page while Notes is %s',
    async (state) => {
      setMockPluginState('notes', state);
      await open('/crm?peek=C-1');
      const links = await tasksAndNotes();
      await expect.poll(() => links.queryByRole('link', { name: 'New note' })).toBeNull();
      expect(links.queryByRole('link', { name: 'Attach a page' })).toBeNull();
      expect(document.querySelector('a[href^="/notes"]')).toBeNull();
      expect(notesRequests).toEqual([]);
    },
  );
});

describe('the company timeline', () => {
  const kinds = async () => {
    const view = within(await screen.findByRole('region', { name: 'Timeline' }));
    return within(await view.findByRole('group', { name: 'Timeline kinds' }));
  };

  it('has a Notes chip while Notes is enabled', async () => {
    await open('/crm/companies/C-1');
    expect((await kinds()).getByRole('button', { name: 'Notes' })).toBeVisible();
  });

  it('has no Notes chip, request or link while Notes is not enabled', async () => {
    setMockPluginState('notes', 'disabled');
    await open('/crm/companies/C-1');
    const chips = await kinds();
    await expect.poll(() => chips.queryByRole('button', { name: 'Notes' })).toBeNull();
    expect(chips.getByRole('button', { name: 'Tasks' })).toBeVisible();
    expect(document.querySelector('a[href^="/notes"]')).toBeNull();
    expect(notesRequests).toEqual([]);
  });
});
