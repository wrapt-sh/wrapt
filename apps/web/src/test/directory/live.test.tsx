import { screen, waitFor, within } from '@testing-library/react';
import { http, HttpResponse } from 'msw';
import { beforeEach, describe, expect, it } from 'vitest';
import { resetMockDirectory } from '@/mocks/directory';
import { resetMockPlugins, setMockPluginState } from '@/mocks/plugins';
import { commitChange, subscribedTopics } from '@/mocks/realtime';
import { open, server, setupCrmWorld, startCrmRealtime } from '../crm/harness';

setupCrmWorld();
beforeEach(() => {
  resetMockDirectory();
  resetMockPlugins();
  setMockPluginState('crm', 'disabled');
});

describe('an open panel', { timeout: 20_000 }, () => {
  it('is read again when its contact changes, and not when another one does', async () => {
    let name = 'Maya Okafor';
    let reads = 0;
    server.use(
      http.get('/api/v1/directory/P-214', async ({ request }) => {
        reads += 1;
        const real = (await (await fetch(request.url.replace('P-214', 'P-301'))).json()) as object;
        return HttpResponse.json({ ...real, ref: 'P-214', name });
      }),
    );
    startCrmRealtime();
    await open('/?peek=P-214');
    const panel = within(await screen.findByRole('dialog', { name: 'Maya Okafor' }));
    await panel.findByRole('region', { name: 'Identifiers' });
    await waitFor(() => {
      expect(subscribedTopics()).toContain('entity:P-214');
    });
    const before = reads;
    name = 'Maya Okafor-Lind';
    commitChange(['entity:P-301'], { ref: 'P-301', event_type: 'directory.person.updated' });
    await new Promise((r) => setTimeout(r, 50));
    expect(reads).toBe(before);
    commitChange(['entity:P-214'], { ref: 'P-214', event_type: 'directory.person.updated' });
    expect(await screen.findByRole('heading', { name: 'Maya Okafor-Lind' })).toBeVisible();
  });
});
