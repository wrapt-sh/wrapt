import { act, cleanup, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { fakeUi, itemId, makeBoardStore } from '../../canvas/test-support';

vi.mock('@/shell/sdk', async () => ({
  parseCommentAnchor: (await vi.importActual<typeof import('@/shell/sdk')>('@/shell/sdk'))
    .parseCommentAnchor,
  ActivityStream: () => null,
  useCommentThreads: () => ({ threads: [], loading: false, error: null }),
  useResolveThread: () => ({ mutate: vi.fn(), isPending: false }),
  PersonAvatar: () => null,
  PersonName: () => null,
  // offline-db registers its wipe on import, and the dock reaches it through the requests.
  registerClearHook: () => () => undefined,
}));

const { canUseComments } = await import('../../canvas/comments/panel-state');
const { registerCommentsExtensions } = await import('../../canvas/comments/register');
const { Dock } = await import('./Dock');
const { ItemMenu } = await import('./ItemMenu');
const { StyleToolbar } = await import('./StyleToolbar');

afterEach(cleanup);

/** A read-only document with the comment permission of a real role, as the board screen sets it. */
function session(role: string) {
  const sticky = { n: 1, t: 'sticky', x: 100, y: 200, w: 150, h: 150, text: 'idea' } as const;
  const store = makeBoardStore([sticky]);
  const ui = fakeUi(store, {}, true);
  ui.setCanComment(canUseComments(role));
  const off = registerCommentsExtensions('B-7', role);
  return { store, ui, off };
}

describe('a commenter on the board screen (ADR-0101)', () => {
  it('has only the Comment tool in the dock, and it starts a thread', async () => {
    const { ui, off } = session('commenter');
    render(<Dock ui={ui} />);
    expect(screen.getByRole('button', { name: 'Comment' })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Hand' })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Sticky note' })).toBeDisabled();
    await userEvent.click(screen.getByRole('button', { name: 'Comment' }));
    expect(ui.state.get().tool).toBe('comment');
    off();
  });

  it('gets the item menu with Copy link and Comment only, and Comment asks for a thread', async () => {
    const { store, ui, off } = session('commenter');
    render(<ItemMenu ui={ui} />);
    act(() => {
      ui.openMenu(itemId(1), { x: 300, y: 200 });
    });
    const labels = within(screen.getByRole('menu', { name: 'Item' }))
      .getAllByRole('menuitem')
      .map((entry) => entry.textContent);
    expect(labels).toEqual([
      expect.stringContaining('Copy link to item'),
      expect.stringContaining('Comment'),
    ]);
    await userEvent.click(screen.getByRole('menuitem', { name: /Comment/ }));
    expect(ui.commentRequest.get()).toEqual({ point: { x: 100, y: 200 }, itemId: itemId(1) });
    expect(store.canUndo).toBe(false);
    off();
  });

  it('gets a style toolbar with Comment and no style control', async () => {
    const { store, ui, off } = session('commenter');
    store.select([itemId(1)]);
    render(<StyleToolbar ui={ui} />);
    const toolbar = screen.getByRole('toolbar', { name: 'Item style' });
    expect(within(toolbar).queryByRole('button', { name: 'Light green' })).toBeNull();
    await userEvent.click(within(toolbar).getByRole('button', { name: 'Comment' }));
    expect(ui.commentRequest.get()).toEqual({ point: { x: 100, y: 200 }, itemId: itemId(1) });
    off();
  });

  it('gives a viewer neither the menu nor the toolbar nor the tool', () => {
    const { store, ui, off } = session('viewer');
    store.select([itemId(1)]);
    render(
      <>
        <StyleToolbar ui={ui} />
        <ItemMenu ui={ui} />
        <Dock ui={ui} />
      </>,
    );
    expect(ui.openMenu(itemId(1), { x: 1, y: 1 })).toBe(false);
    expect(screen.queryByRole('toolbar', { name: 'Item style' })).toBeNull();
    expect(screen.queryByRole('menu', { name: 'Item' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Comment' })).toBeDisabled();
    off();
  });
});
