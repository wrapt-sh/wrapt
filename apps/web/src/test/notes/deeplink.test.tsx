import { act, configure, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { open, setupNotesWorld } from './harness';

/*
 * Block deep links (WK2b E5, NTS-FR-16, ADR-0026): once the provider has synced, a URL hash
 * `#<block id>` scrolls to the block and highlights it for 2 s. Ids are the ones the editor wrote
 * into the page (a block without an id gets one when the page opens).
 */
setupNotesWorld();

const scroll = vi.fn();
beforeAll(() => {
  configure({ asyncUtilTimeout: 8000 });
  vi.setConfig({ testTimeout: 20_000 });
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Element.prototype.scrollIntoView = scroll;
});
afterEach(() => {
  scroll.mockClear();
});

const body = () => document.querySelector<HTMLElement>('.ProseMirror');
/** Opens the page once so the editor writes block ids, and returns the id of its second block. */
async function blockId(): Promise<string> {
  const view = await open('/notes/N-4');
  await screen.findByRole('textbox', { name: 'Page body' });
  let id = '';
  await waitFor(() => {
    id = body()?.querySelectorAll('[data-id]')[1]?.getAttribute('data-id') ?? '';
    expect(id).not.toBe('');
  });
  // Let the ids reach the server before the page is closed.
  await act(async () => {
    await new Promise((r) => setTimeout(r, 200));
  });
  view.unmount();
  scroll.mockClear();
  return id;
}
const flashed = () => document.querySelector('style[data-block-flash]');

describe('block deep links (WK2b E5)', { timeout: 20_000 }, () => {
  it('scrolls to the block and highlights it for 2 s once the page has synced', async () => {
    const id = await blockId();
    await open(`/notes/N-4#${id}`);
    await waitFor(() => {
      expect(flashed()).not.toBeNull();
    });
    expect(flashed()?.getAttribute('data-block-flash')).toBe(id);
    expect(scroll).toHaveBeenCalled();
    await waitFor(() => {
      expect(flashed()).toBeNull();
    });
  });

  it('does not animate the scroll under prefers-reduced-motion', async () => {
    const id = await blockId();
    vi.stubGlobal('matchMedia', (query: string) => ({
      matches: query.includes('prefers-reduced-motion'),
      media: query,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      addListener: () => undefined,
      removeListener: () => undefined,
      dispatchEvent: () => false,
      onchange: null,
    }));
    try {
      await open(`/notes/N-4#${id}`);
      await waitFor(() => {
        expect(scroll).toHaveBeenCalled();
      });
      expect(scroll.mock.calls[0]?.[0]).toMatchObject({ behavior: 'auto' });
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('says so when the block is no longer on the page', async () => {
    await open('/notes/N-4#not-a-block');
    expect(await screen.findByText('That section is no longer on this page')).toBeVisible();
    expect(flashed()).toBeNull();
  });

  it('works for a hash that arrives through /r/N-4', async () => {
    const id = await blockId();
    const { router } = await open('/notes/N-6');
    await screen.findByRole('textbox', { name: 'Page body' });
    await act(async () => {
      await router.navigate({ href: `/r/N-4#${id}` } as never);
    });
    await waitFor(() => {
      expect(flashed()?.getAttribute('data-block-flash')).toBe(id);
    });
  });

  it('shows nothing without a hash', async () => {
    await open('/notes/N-4');
    await screen.findByRole('textbox', { name: 'Page body' });
    expect(screen.queryByText('That section is no longer on this page')).toBeNull();
    expect(scroll).not.toHaveBeenCalled();
  });
});
