import { screen, waitFor, within } from '@testing-library/react';
import { entityKey } from '@wrapt/api-client/query';
import { http, HttpResponse } from 'msw';
import { beforeEach, describe, expect, it } from 'vitest';
import { resetMockDirectory } from '@/mocks/directory';
import { resetMockPlugins, setMockPluginState } from '@/mocks/plugins';
import { commitChange, subscribedTopics } from '@/mocks/realtime';
import { open, queryClient, server, setupCrmWorld, startCrmRealtime } from '../crm/harness';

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

  it('is read again at a version the cached person of the CRM already has', async () => {
    let reads = 0;
    server.events.on('request:start', ({ request }) => {
      if (new URL(request.url).pathname === '/api/v1/directory/P-214') reads += 1;
    });
    startCrmRealtime();
    await open('/?peek=P-214');
    await screen.findByRole('region', { name: 'Identifiers' });
    await waitFor(() => {
      expect(subscribedTopics()).toContain('entity:P-214');
    });
    const crm = entityKey('crm', 'P-214');
    queryClient.setQueryData(crm, { ref: 'P-214', version: 7 });
    const before = reads;
    const change = { ref: 'P-214', event_type: 'directory.person.updated' };
    // A field another plugin adds changes the contact, not the version of its row.
    commitChange(['entity:P-214'], { ...change, version: 7 });
    await waitFor(() => {
      expect(reads).toBe(before + 1);
    });
    expect(queryClient.getQueryState(crm)?.isInvalidated).toBe(false);
    commitChange(['entity:P-214'], { ...change, version: 8 });
    await waitFor(() => {
      expect(reads).toBe(before + 2);
    });
    expect(queryClient.getQueryState(crm)?.isInvalidated).toBe(true);
    server.events.removeAllListeners();
  });
});
