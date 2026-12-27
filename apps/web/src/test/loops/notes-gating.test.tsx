import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { resetMockPlugins, setMockPluginState } from '@/mocks/plugins';
import { open, server, setupLoopsWorld } from './harness';

/*
 * The loop dialog asks Notes for its spaces only while Notes is enabled (PL7 Notes, T6).
 */
setupLoopsWorld();

let spaceReads: string[] = [];
beforeEach(() => {
  spaceReads = [];
  server.events.on('request:start', ({ request }) => {
    const { pathname } = new URL(request.url);
    if (pathname.startsWith('/api/v1/notes')) spaceReads.push(`${request.method} ${pathname}`);
  });
});
afterEach(() => {
  server.events.removeAllListeners();
  resetMockPlugins();
});

const digest = async () => {
  await open('/loops/L-2?new=1');
  const d = within(await screen.findByRole('dialog', { name: /loop$/ }));
  await userEvent.setup().click(await d.findByRole('button', { name: 'Weekly work digest' }));
  return d;
};

describe('the digest template of the loop dialog', () => {
  it('reads the Notes spaces while Notes is enabled', async () => {
    const d = await digest();
    expect(await d.findByRole('combobox', { name: 'Notes space' })).toBeVisible();
    expect(spaceReads).toContain('GET /api/v1/notes/spaces');
  });

  it.each(['disabled', 'maintenance', 'purged'] as const)(
    'reads nothing from Notes while Notes is %s',
    async (state) => {
      setMockPluginState('notes', state);
      const d = await digest();
      expect(await d.findByRole('combobox', { name: 'Notes space' })).toBeVisible();
      expect(spaceReads).toEqual([]);
    },
  );
});
