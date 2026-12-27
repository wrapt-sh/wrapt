import type { BoardItem } from '@wrapt/board-engine';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { setCardFaceResolver } from '../canvas/find/card-face';
import { boardItem, fakeUi, itemId, makeBoardStore } from '../canvas/test-support';
import { installFakeShortcutSdk } from '../shortcuts/fake-registry';
import { BoardKeys } from '../shortcuts/test-surface';
import type { BoardVersion } from './types';

const sticky = (n: number, text: string, x = n * 200): BoardItem =>
  boardItem({ t: 'sticky', id: itemId(n), text, g: [x, 0, 100, 100, 0, null] });

// What each saved version holds, by id (the mock turns the "portable" payload into these items).
const SAVED: Record<string, BoardItem[]> = {
  v1: [sticky(1, 'Goals'), sticky(2, 'Risks'), sticky(3, 'Old idea')],
  v2: [sticky(1, 'Goals'), sticky(2, 'Risks, reworded')],
  v3: [
    sticky(1, 'Goals'),
    boardItem({ t: 'ref_card', id: itemId(9), d: { ref: 'T-42', title: 'Stale' } }),
  ],
};

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  // The registry hooks are the module's fake (the real registry is covered by the shell's tests).
  ...(await import('../shortcuts/fake-registry')).fakeShortcutSdk,
  entityQuery: () => undefined,
}));
vi.mock('./api', () => ({
  versionDetailQuery: (_ref: string, id: string) => ({
    queryKey: ['version', id],
    queryFn: () => Promise.resolve({ items: [id] }),
  }),
  portableToItems: (items: readonly unknown[]) => SAVED[String(items[0])] ?? [],
}));

const { CompareView, CURRENT } = await import('./CompareView');

const version = (id: string, label: string): BoardVersion =>
  ({
    id,
    kind: 'manual',
    label,
    created_by: 'user:00000000-0000-7000-8000-000000000001',
    created_at: '2026-10-31T10:00:00Z',
    item_count: 2,
  }) as BoardVersion;

const versions = [version('v2', 'After review'), version('v1', 'First draft')];

function mount(
  initialA: string,
  initialB: string,
  current: BoardItem[],
  onClose = vi.fn(),
  board?: ReturnType<typeof fakeUi>,
) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <>
      {board !== undefined && <BoardKeys ui={board} />}
      <QueryClientProvider client={client}>
        <CompareView
          boardKey="B-7"
          versions={versions}
          initialA={initialA}
          initialB={initialB}
          currentItems={current}
          onClose={onClose}
        />
      </QueryClientProvider>
    </>,
  );
  return onClose;
}

let uninstall: () => void = () => undefined;
beforeEach(() => {
  uninstall = installFakeShortcutSdk();
  // jsdom has no Canvas 2D; the picture is covered by compare-paint.test.ts.
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(null);
});
afterEach(() => {
  uninstall();
  vi.restoreAllMocks();
});

describe('the compare view (BD7c1 B3)', () => {
  it('compares two versions: counts in the legend, names in the list, no restore', async () => {
    mount('v1', 'v2', []);
    const legend = await screen.findByRole('group', { name: 'Legend' });
    expect(within(legend).getByText('Added')).toHaveTextContent('Added 0');
    expect(within(legend).getByText('Changed')).toHaveTextContent('Changed 1');
    expect(within(legend).getByText('Removed')).toHaveTextContent('Removed 1');
    const list = screen.getByRole('list', { name: 'Changed items' });
    expect(within(list).getByText('Risks, reworded')).toBeInTheDocument();
    expect(within(list).getByText('Old idea')).toBeInTheDocument();
    expect(within(list).getByText(/changed \(text\)/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /restore/i })).toBeNull();
    expect(screen.getByRole('img', { name: /First draft/ })).toBeInTheDocument();
  });

  it('compares a version with the current board (one GET, the other side is live)', async () => {
    mount('v1', CURRENT, [sticky(1, 'Goals'), sticky(4, 'New thing')]);
    const list = await screen.findByRole('list', { name: 'Changed items' });
    expect(within(list).getByText('New thing')).toBeInTheDocument();
    expect(within(list).getByText(/Sticky note · added/)).toBeInTheDocument();
    expect(within(list).getAllByRole('listitem')).toHaveLength(3);
  });

  it('says two identical sides are identical, and never shows an id', async () => {
    mount('v1', 'v1', []);
    expect(await screen.findByText('These two are identical.')).toBeInTheDocument();
    expect(screen.queryByText(new RegExp(itemId(1)))).toBeNull();
  });

  it('recomputes when B is changed to the current board, and closes', async () => {
    const onClose = mount('v1', 'v2', []);
    await screen.findByRole('list', { name: 'Changed items' });
    await userEvent.selectOptions(screen.getByLabelText('B (after)'), CURRENT);
    await waitFor(() => {
      expect(screen.getByRole('group', { name: 'Legend' })).toHaveTextContent('Removed 3');
    });
    const footer = document.querySelector<HTMLElement>('[data-slot="dialog-footer"]');
    if (footer === null) throw new Error('no footer');
    await userEvent.click(within(footer).getByRole('button', { name: 'Close' }));
    expect(onClose).toHaveBeenCalled();
  });

  it('stops following a card title when access to the card is taken away', async () => {
    const stop = setCardFaceResolver(() => ({ available: true, title: 'Pricing page' }));
    try {
      mount('v1', 'v3', []);
      const list = await screen.findByRole('list', { name: 'Changed items' });
      expect(within(list).getByText('Pricing page')).toBeInTheDocument();
      act(() => {
        setCardFaceResolver(() => ({ available: false, title: '' }));
      });
      expect(within(list).queryByText('Pricing page')).toBeNull();
      expect(within(list).getByText('Unavailable card')).toBeInTheDocument();
    } finally {
      stop();
    }
  });

  it('keeps the board keys off while it is open: Backspace does not delete, Esc closes', async () => {
    const store = makeBoardStore([{ n: 1, x: 0, y: 0 }]);
    store.select([itemId(1)]);
    const onClose = mount('v1', 'v2', [], vi.fn(), fakeUi(store));
    await screen.findByRole('list', { name: 'Changed items' });
    const footer = document.querySelector<HTMLElement>('[data-slot="dialog-footer"]');
    if (footer === null) throw new Error('no footer');
    const close = within(footer).getByRole('button', { name: 'Close' });
    close.focus();
    fireEvent.keyDown(close, { key: 'Backspace', code: 'Backspace' });
    fireEvent.keyDown(close, { key: 'Delete', code: 'Delete' });
    expect(store.sortedItems()).toHaveLength(1);
    fireEvent.keyDown(close, { key: 'Escape', code: 'Escape' });
    // One Escape closes once: the dialog and the overlay binding must not both call onClose.
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(store.selection).toEqual([itemId(1)]);
  });
});
