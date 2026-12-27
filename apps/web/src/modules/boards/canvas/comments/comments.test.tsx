import { act, cleanup, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeUi, itemId, makeBoardStore } from '../test-support';
import type { ThreadLike } from './pin-model';

const state = vi.hoisted(() => ({ threads: [] as unknown[] }));
const resolve = vi.hoisted(() => vi.fn());

vi.mock('@/shell/sdk', async () => ({
  parseCommentAnchor: (await vi.importActual<typeof import('@/shell/sdk')>('@/shell/sdk'))
    .parseCommentAnchor,
  ActivityStream: ({
    subject,
    anchor,
    variant,
    rootId,
    onThreadCreated,
  }: {
    subject: string;
    anchor?: { item: string } | { x: number; y: number } | null;
    variant?: string;
    rootId?: string | null;
    onThreadCreated?: (rootId: string) => void;
  }) => (
    <section aria-label="Comments">
      <p>
        Thread of {subject} {variant ?? 'panel'} {JSON.stringify(anchor ?? null)}
      </p>
      <p>Root {rootId === undefined ? 'unset' : String(rootId)}</p>
      <button
        type="button"
        onClick={() => {
          onThreadCreated?.('t-created');
        }}
      >
        Post first comment
      </button>
      <textarea aria-label="Write a comment" />
    </section>
  ),
  useCommentThreads: () => ({ threads: state.threads, loading: false, error: null }),
  useResolveThread: () => ({ mutate: resolve, isPending: false }),
  PersonAvatar: () => null,
  PersonName: ({ userId }: { userId: string }) => <span>{userId}</span>,
}));

const { CommentsPanel } = await import('./CommentsList');
const { CommentPins } = await import('./Pins');
const {
  activeThread,
  canUseComments,
  closeComments,
  closeThread,
  commentsFilter,
  commentsOpen,
  openComments,
  openThread,
} = await import('./panel-state');
const { registerCommentsExtensions } = await import('./register');
const { boardExtensions } = await import('../extensions');
const { itemMenuEntries } = await import('../../components/shell/ItemMenu');

const thread = (
  id: string,
  anchor: ThreadLike['root']['anchor'],
  replies = 0,
  resolved = false,
  author = 'maya',
): ThreadLike => ({
  root: {
    id,
    anchor,
    resolved_at: resolved ? '2026-11-01T10:00:00Z' : null,
    deleted_at: null,
    body_md: `Question ${id}`,
    author_user_id: author,
  },
  replies: Array.from({ length: replies }, () => ({ deleted_at: null })),
});

const store = () =>
  makeBoardStore([
    { n: 1, t: 'sticky', x: 100, y: 50, w: 100, h: 100, text: 'idea' },
    { n: 2, t: 'sticky', x: 400, y: 300, w: 100, h: 100, text: 'other' },
  ]);

beforeEach(() => {
  state.threads = [];
  resolve.mockReset();
  closeComments();
  closeThread();
  commentsFilter.set('open');
});
afterEach(cleanup);

describe('who may comment', () => {
  it('gives viewers comments off and everyone else comments', () => {
    expect(canUseComments('viewer')).toBe(false);
    expect(canUseComments(undefined)).toBe(false);
    for (const role of ['commenter', 'editor', 'owner']) expect(canUseComments(role)).toBe(true);
  });
});

describe('the header Comments list (BRD-FR-39)', () => {
  const setup = (role = 'editor') => {
    const ui = fakeUi(store());
    render(<CommentsPanel ui={ui} boardKey="B-7" boardRole={role} />);
    return ui;
  };

  it('is closed until opened, and never shown to a viewer', () => {
    setup();
    expect(screen.queryByRole('complementary', { name: 'Comments' })).toBeNull();
    cleanup();
    setup('viewer');
    act(() => {
      openComments();
    });
    expect(screen.queryByRole('complementary', { name: 'Comments' })).toBeNull();
  });

  it('lists open threads first and resolved ones under the Resolved tab', async () => {
    state.threads = [
      thread('t1', { item: itemId(1) }, 1),
      thread('t2', { x: 5, y: 6 }, 0, true),
      thread('t3', { item: itemId(2) }),
      thread('board', null, 4),
    ];
    setup();
    act(() => {
      openComments();
    });
    const open = screen.getByRole('list', { name: 'Open comments' });
    expect(within(open).getAllByRole('listitem')).toHaveLength(2);
    expect(within(open).getByText('Question t1')).toBeInTheDocument();
    expect(within(open).queryByText('Question t2')).toBeNull();
    expect(within(open).queryByText('Question board')).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Resolved' }));
    const resolved = screen.getByRole('list', { name: 'Resolved comments' });
    expect(within(resolved).getByText('Question t2')).toBeInTheDocument();
    expect(within(resolved).queryByText('Question t1')).toBeNull();
    expect(screen.getByRole('button', { name: 'Resolved' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
  });

  it('says so when a tab has nothing', async () => {
    setup();
    act(() => {
      openComments();
    });
    expect(screen.getByText('No open comments.')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Resolved' }));
    expect(screen.getByText('No resolved comments.')).toBeInTheDocument();
  });

  it('jumps to the pin on a click: brings the item into view, selects it, opens its thread', async () => {
    state.threads = [thread('t1', { item: itemId(2) }, 1)];
    const ui = setup();
    const setViewport = vi.spyOn(ui.session.store, 'setViewport');
    act(() => {
      openComments();
    });
    await userEvent.click(screen.getByText('Question t1'));
    expect(setViewport).toHaveBeenCalledTimes(1);
    expect(ui.session.store.selection).toEqual([itemId(2)]);
    expect(activeThread.get()).toEqual({ anchor: { item: itemId(2) }, rootId: 't1' });
  });

  it('jumps to a point anchor without selecting anything', async () => {
    state.threads = [thread('t1', { x: 900, y: 40 })];
    const ui = setup();
    const setViewport = vi.spyOn(ui.session.store, 'setViewport');
    act(() => {
      openComments();
    });
    await userEvent.click(screen.getByText('Question t1'));
    expect(setViewport).toHaveBeenCalledTimes(1);
    expect(ui.session.store.selection).toEqual([]);
    expect(activeThread.get()).toEqual({ anchor: { x: 900, y: 40 }, rootId: 't1' });
  });

  it('keeps the board-level thread as the Board entry', async () => {
    setup();
    act(() => {
      openComments();
    });
    await userEvent.click(screen.getByRole('button', { name: /^Board/ }));
    expect(screen.getByText('Thread of B-7 panel null')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Back to comments' }));
    expect(screen.queryByText(/Thread of B-7/)).toBeNull();
  });

  it('closes with its button', async () => {
    setup('owner');
    act(() => {
      openComments();
    });
    await userEvent.click(screen.getByRole('button', { name: 'Close comments' }));
    expect(commentsOpen.get()).toBe(false);
  });
});

describe('the pins on the canvas', () => {
  const setup = (role = 'editor') => {
    const ui = fakeUi(store());
    const view = render(<CommentPins ui={ui} boardKey="B-7" boardRole={role} />);
    return { ui, ...view };
  };

  it('shows a pin with the count of root and replies for each open anchored thread', () => {
    state.threads = [
      thread('t1', { item: itemId(1) }, 2),
      thread('t2', { x: 500, y: 20 }),
      thread('board', null, 3),
    ];
    setup();
    expect(screen.getByRole('button', { name: 'Comment thread, 3 comments' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Comment thread, 1 comment' })).toBeInTheDocument();
    expect(screen.getAllByRole('button')).toHaveLength(2);
  });

  it('places an item pin at the item’s top-right corner and a point pin at the point', () => {
    state.threads = [thread('t1', { item: itemId(1) }), thread('t2', { x: 500, y: 20 })];
    setup();
    const [item, point] = screen.getAllByRole('button');
    // The pin's bottom-left sits on the anchor: 28 px above it.
    expect(item).toHaveStyle({ left: '200px', top: '22px' });
    expect(point).toHaveStyle({ left: '500px', top: '-8px' });
  });

  it('hides a resolved thread’s pin, and brings it back when reopened', () => {
    state.threads = [thread('t1', { item: itemId(1) }, 1)];
    const { ui, rerender } = setup();
    expect(screen.getAllByRole('button')).toHaveLength(1);
    state.threads = [thread('t1', { item: itemId(1) }, 1, true)];
    rerender(<CommentPins ui={ui} boardKey="B-7" boardRole="editor" />);
    expect(screen.queryAllByRole('button')).toHaveLength(0);
    state.threads = [thread('t1', { item: itemId(1) }, 1)];
    rerender(<CommentPins ui={ui} boardKey="B-7" boardRole="editor" />);
    expect(screen.getAllByRole('button')).toHaveLength(1);
  });

  it('draws no pin for an item that was deleted', () => {
    state.threads = [thread('t1', { item: 'gone0000001' })];
    setup();
    expect(screen.queryAllByRole('button')).toHaveLength(0);
  });

  it('opens the thread beside the pin, with Resolve, and closes it with Resolve', async () => {
    state.threads = [thread('t1', { item: itemId(1) }, 1)];
    setup();
    await userEvent.click(screen.getByRole('button', { name: 'Comment thread, 2 comments' }));
    const popover = screen.getByRole('dialog', { name: 'Comment thread' });
    expect(
      within(popover).getByText(`Thread of B-7 thread {"item":"${itemId(1)}"}`),
    ).toBeInTheDocument();
    resolve.mockImplementation((_vars: unknown, options?: { onSuccess?: () => void }) => {
      options?.onSuccess?.();
    });
    await userEvent.click(within(popover).getByRole('button', { name: 'Resolve' }));
    expect(resolve).toHaveBeenCalledWith({ id: 't1', resolved: true }, expect.anything());
    expect(screen.queryByRole('dialog', { name: 'Comment thread' })).toBeNull();
  });

  it('offers Reopen on a resolved thread opened from the list', async () => {
    state.threads = [thread('t1', { item: itemId(1) }, 0, true)];
    setup();
    act(() => {
      openThread({ item: itemId(1) }, 't1');
    });
    const popover = screen.getByRole('dialog', { name: 'Comment thread' });
    await userEvent.click(within(popover).getByRole('button', { name: 'Reopen' }));
    expect(resolve).toHaveBeenCalledWith({ id: 't1', resolved: false }, expect.anything());
  });

  it('has no Resolve for a thread that does not exist yet, and closes with its button', async () => {
    setup();
    act(() => {
      openThread({ x: 10, y: 10 });
    });
    const popover = screen.getByRole('dialog', { name: 'Comment thread' });
    expect(within(popover).queryByRole('button', { name: 'Resolve' })).toBeNull();
    expect(within(popover).getByText('Thread of B-7 thread {"x":10,"y":10}')).toBeInTheDocument();
    await userEvent.click(within(popover).getByRole('button', { name: 'Close thread' }));
    expect(activeThread.get()).toBeNull();
  });

  it('opens an item thread for a comment request on an item, and takes the request', () => {
    const { ui } = setup();
    act(() => {
      ui.commentRequest.set({ point: { x: 100, y: 50 }, itemId: itemId(1) });
    });
    expect(activeThread.get()).toEqual({ anchor: { item: itemId(1) }, rootId: null });
    expect(ui.commentRequest.get()).toBeNull();
    expect(screen.getByRole('dialog', { name: 'Comment thread' })).toBeInTheDocument();
  });

  it('opens a point thread on a click of the comment tool', () => {
    const { ui } = setup();
    act(() => {
      ui.setTool('comment');
      for (const type of ['down', 'up'] as const) {
        ui.pointer({
          type,
          world: { x: 50, y: 60 },
          screen: { x: 50, y: 60 },
          shift: false,
          alt: false,
          meta: false,
          button: 0,
          time: 0,
        });
      }
    });
    expect(activeThread.get()).toEqual({ anchor: { x: 50, y: 60 }, rootId: null });
    expect(ui.commentRequest.get()).toBeNull();
  });

  it('takes the request and draws nothing for a viewer', () => {
    state.threads = [thread('t1', { item: itemId(1) })];
    const { ui } = setup('viewer');
    act(() => {
      ui.commentRequest.set({ point: { x: 1, y: 1 }, itemId: itemId(1) });
    });
    expect(activeThread.get()).toBeNull();
    expect(ui.commentRequest.get()).toBeNull();
    expect(screen.queryAllByRole('button')).toHaveLength(0);
  });
});

describe('threads that share an item (BRD-FR-39)', () => {
  const both = (): ThreadLike[] => [
    thread('old', { item: itemId(1) }, 1, true),
    thread('new', { item: itemId(1) }, 0),
  ];

  it('acts on the pin’s own thread: Resolve, the composer and the list are the open root’s', async () => {
    state.threads = both();
    render(<CommentPins ui={fakeUi(store())} boardKey="B-7" boardRole="editor" />);
    // Only the open thread has a pin; its popover is for it, not for the resolved one.
    await userEvent.click(screen.getByRole('button', { name: 'Comment thread, 1 comment' }));
    const popover = screen.getByRole('dialog', { name: 'Comment thread' });
    expect(within(popover).getByText('Root new')).toBeInTheDocument();
    expect(within(popover).queryByRole('button', { name: 'Reopen' })).toBeNull();
    await userEvent.click(within(popover).getByRole('button', { name: 'Resolve' }));
    expect(resolve).toHaveBeenCalledWith({ id: 'new', resolved: true }, expect.anything());
  });

  it('opens the resolved thread from the list on its own root, with Reopen', async () => {
    state.threads = both();
    const ui = fakeUi(store());
    render(
      <>
        <CommentsPanel ui={ui} boardKey="B-7" boardRole="editor" />
        <CommentPins ui={ui} boardKey="B-7" boardRole="editor" />
      </>,
    );
    act(() => {
      openComments();
    });
    await userEvent.click(screen.getByRole('button', { name: 'Resolved' }));
    await userEvent.click(screen.getByText('Question old'));
    const popover = screen.getByRole('dialog', { name: 'Comment thread' });
    expect(within(popover).getByText('Root old')).toBeInTheDocument();
    await userEvent.click(within(popover).getByRole('button', { name: 'Reopen' }));
    expect(resolve).toHaveBeenCalledWith({ id: 'old', resolved: false }, expect.anything());
  });

  it('gives two open threads on one item a pin each, side by side, each opening its own', async () => {
    state.threads = [thread('a', { item: itemId(1) }), thread('b', { item: itemId(1) }, 2)];
    render(<CommentPins ui={fakeUi(store())} boardKey="B-7" boardRole="editor" />);
    const [first, second] = screen.getAllByRole('button');
    expect(first).toHaveStyle({ left: '200px' });
    expect(second).toHaveStyle({ left: '244px' });
    await userEvent.click(second as HTMLElement);
    expect(screen.getByText('Root b')).toBeInTheDocument();
    await userEvent.click(first as HTMLElement);
    expect(screen.getByText('Root a')).toBeInTheDocument();
    expect(screen.queryByText('Root b')).toBeNull();
  });

  it('turns a new thread into the created root once its first comment is posted', async () => {
    const ui = fakeUi(store());
    render(<CommentPins ui={ui} boardKey="B-7" boardRole="editor" />);
    act(() => {
      openThread({ item: itemId(1) });
    });
    expect(screen.getByText('Root null')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Post first comment' }));
    expect(activeThread.get()).toEqual({ anchor: { item: itemId(1) }, rootId: 't-created' });
  });
});

describe('a thread on a deleted item (ADR-0101)', () => {
  it('opens from the Comments list in a popover labelled “On a deleted item”', async () => {
    state.threads = [thread('t1', { item: 'gone0000001' }, 1)];
    const ui = fakeUi(store());
    render(
      <>
        <CommentsPanel ui={ui} boardKey="B-7" boardRole="commenter" />
        <CommentPins ui={ui} boardKey="B-7" boardRole="commenter" />
      </>,
    );
    act(() => {
      openComments();
    });
    await userEvent.click(screen.getByText('Question t1'));
    const popover = screen.getByRole('dialog', { name: 'Comment thread' });
    expect(within(popover).getByText('On a deleted item')).toBeInTheDocument();
    expect(within(popover).getByText('Root t1')).toBeInTheDocument();
    await userEvent.click(within(popover).getByRole('button', { name: 'Resolve' }));
    expect(resolve).toHaveBeenCalledWith({ id: 't1', resolved: true }, expect.anything());
  });

  it('still labels a thread whose item exists “On an item”, and a point “On the board”', () => {
    state.threads = [thread('t1', { item: itemId(1) }), thread('t2', { x: 5, y: 5 })];
    render(<CommentPins ui={fakeUi(store())} boardKey="B-7" boardRole="editor" />);
    act(() => {
      openThread({ item: itemId(1) }, 't1');
    });
    expect(screen.getByText('On an item')).toBeInTheDocument();
    act(() => {
      openThread({ x: 5, y: 5 }, 't2');
    });
    expect(screen.getByText('On the board')).toBeInTheDocument();
  });
});

describe('registration', () => {
  it('registers the list, the pins and the item menu entry, and takes them out again', () => {
    const overlays = boardExtensions.overlays.list().length;
    const extras = boardExtensions.itemMenuExtras.list().length;
    const off = registerCommentsExtensions('B-7', 'owner');
    const ids = boardExtensions.overlays.list().map((r) => r.id);
    expect(ids).toContain('comments.panel');
    expect(ids).toContain('comments.pins');
    expect(boardExtensions.itemMenuExtras.list().map((r) => r.id)).toContain('comments.item');
    off();
    expect(boardExtensions.overlays.list()).toHaveLength(overlays);
    expect(boardExtensions.itemMenuExtras.list()).toHaveLength(extras);
  });

  it('adds Comment to the item menu, which asks for a thread on the item', () => {
    const off = registerCommentsExtensions('B-7', 'editor');
    const ui = fakeUi(store());
    const entry = itemMenuEntries(ui, itemId(1)).find((e) => e.label === 'Comment');
    expect(entry).toBeDefined();
    act(() => {
      entry?.run();
    });
    expect(ui.commentRequest.get()).toEqual({ point: { x: 100, y: 50 }, itemId: itemId(1) });
    off();
  });

  it('leaves Comment out of the item menu for a viewer', () => {
    const off = registerCommentsExtensions('B-7', 'viewer');
    const ui = fakeUi(store());
    expect(itemMenuEntries(ui, itemId(1)).some((e) => e.label === 'Comment')).toBe(false);
    off();
  });
});
