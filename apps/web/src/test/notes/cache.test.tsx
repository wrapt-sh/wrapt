import { screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { open, queryClient, setupNotesWorld } from './harness';

/*
 * How the Notes lists share the entity ledger (ADR-0021): the recent list
 * carries summaries, the tree carries rank and child counts, and neither may erase what a full
 * page fetch brought. The cache is read by key, as the module's own tests may not be imported here.
 */
setupNotesWorld();

const titled = (title: string) => screen.findByDisplayValue(title);

/** Every cached tree query's nodes (wrapped or plain), keyed by page. */
function treeNodes(): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const q of queryClient.getQueryCache().getAll()) {
    const key = q.queryKey;
    if (key[0] !== 'notes' || key[1] !== 'list') continue;
    if ((key[3] as { view?: string } | undefined)?.view !== 'tree') continue;
    const items = (q.state.data as { items?: Record<string, unknown>[] } | undefined)?.items ?? [];
    for (const item of items) {
      const node = (item['node'] ?? item) as { key: string };
      out[node.key] = node;
    }
  }
  return out;
}

describe('list queries over the entity ledger', () => {
  it('keeps the space, breadcrumbs and attached refs of a cached page when /notes lists summaries (M1)', async () => {
    const { router } = await open('/notes/N-4');
    await titled('Pricing page copy');
    const before = queryClient.getQueryData<{ space: { id: string }; attached: unknown[] }>([
      'notes',
      'entity',
      'N-4',
    ]);
    expect(before?.space.id).toBeTruthy();
    // /notes reads the recent list (summaries), then hands over to the most recent page.
    await router.navigate({ to: '/notes' });
    await waitFor(() => {
      expect(
        queryClient.getQueryData(['notes', 'list', 'notes', { view: 'recent' }]),
      ).toBeDefined();
    });
    const cached = queryClient.getQueryData<{ space?: { id: string }; attached?: unknown[] }>([
      'notes',
      'entity',
      'N-4',
    ]);
    expect(cached?.space?.id).toBe(before?.space.id);
    expect(cached?.attached).toEqual(before?.attached);
    // Reopening the page does not crash.
    await router.navigate({ to: '/notes/$key', params: { key: 'N-4' } });
    await titled('Pricing page copy');
  });

  it('keeps rank and child_count of a tree row when the page is fetched in full (M2)', async () => {
    const { router } = await open('/notes/N-2');
    const el = await screen.findByRole('tree', { name: 'Pages' });
    await within(el).findAllByRole('treeitem', {}, { timeout: 10_000 });
    await waitFor(
      () => {
        expect(within(el).queryAllByText('Loading pages…')).toHaveLength(0);
      },
      // Every space's rows may still be loading together on a slow runner.
      { timeout: 10_000 },
    );
    await screen.findByRole('textbox', { name: 'Page body' });
    const before = treeNodes();
    expect(Object.keys(before)).toContain('N-2');
    await router.navigate({ to: '/notes/$key', params: { key: 'N-1' } });
    await screen.findByRole('textbox', { name: 'Page body' });
    const after = treeNodes();
    expect(after).toEqual(before);
    for (const node of Object.values(after)) {
      expect(node).toHaveProperty('rank');
      expect(node).toHaveProperty('child_count');
    }
  });
});
