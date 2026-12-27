import { yDocToJSON } from '@wrapt/editor/collab';
import { serializeMarkdown } from '@wrapt/editor/markdown';
import { act, configure, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { configureMockCollab, getCollabServer } from '@/mocks/collab';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockNotes } from '@/mocks/notes';
import { installFastTimers, type FastTimers } from './clock';
import { open, server as msw, setupNotesWorld } from './harness';

/*
 * The page body, the save indicator, the navigation guard, "Editing now" and the access and closed
 * states (WK2b E2, E2b, E3, E4) over the mock collaboration socket. The provider's timers run ten
 * times faster (`clock.ts`); acknowledgements are manual where a test needs to withhold them.
 */
setupNotesWorld();

const MAYA = MOCK_USERS[0]?.user.id ?? '';
const note = (key: string) => {
  const found = mockNotes.notes.get(key);
  if (!found) throw new Error(`no fixture ${key}`);
  return found;
};

let clock: FastTimers;
const savedLabel = 'Saved';
const savingLabel = 'Saving…';
const offlineLabel = 'Offline — changes kept in this tab';

beforeAll(() => {
  // The first test loads the editor chunk; jsdom has no layout.
  // Timers run ten times faster in these tests (clock.ts), and Testing Library's timeout with them.
  configure({ asyncUtilTimeout: 40_000 });
  vi.setConfig({ testTimeout: 15_000 });
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
});

beforeEach(() => {
  clock = installFastTimers();
});
afterEach(() => {
  clock.restore();
});

interface TipTap {
  isEditable: boolean;
  commands: { insertContentAt(position: number, content: string): boolean };
  getText(): string;
}
const proseMirror = () => document.querySelector<HTMLElement & { editor?: TipTap }>('.ProseMirror');
const editor = (): TipTap => {
  const dom = proseMirror();
  if (!dom?.editor) throw new Error('no editor mounted');
  return dom.editor;
};
const typeText = (text: string) => {
  act(() => {
    editor().commands.insertContentAt(1, text);
  });
};
const bodyReady = async () => {
  await screen.findByRole('textbox', { name: 'Page body' });
  await waitFor(() => {
    expect(proseMirror()?.getAttribute('contenteditable')).not.toBeNull();
  });
};
const label = (text: string) => screen.findByText(text);
/** Acknowledges everything the server has seen (the editor writes block ids when a page opens) until "Saved". */
const settled = (key = 'N-4') =>
  waitFor(() => {
    act(() => {
      getCollabServer().ack(note(key).id, MAYA);
    });
    expect(screen.getByText(savedLabel)).toBeVisible();
  });
const serverMarkdown = (key: string) =>
  serializeMarkdown(yDocToJSON(getCollabServer().doc(note(key).id)));
const frames = (key: string) => getCollabServer().received.filter((f) => f.noteId === note(key).id);
const announcement = () =>
  document.querySelector('[data-slot="save-announcement"]')?.textContent ?? null;

describe('the page body and the save indicator (WK2b E2)', () => {
  it('mounts the editor on the note UUID for the current user', async () => {
    await open('/notes/N-4');
    await bodyReady();
    await waitFor(() => {
      expect(frames('N-4').some((f) => f.t === 'join' && f.userId === MAYA)).toBe(true);
    });
    expect(await screen.findByRole('heading', { name: 'Plans', level: 2 })).toBeVisible();
    expect(editor().isEditable).toBe(true);
  });

  it('says Saving… after typing and Saved after the acknowledgement', async () => {
    configureMockCollab({ acks: 'manual' });
    await open('/notes/N-4');
    await bodyReady();
    await settled();
    typeText('Typed: ');
    await label(savingLabel);
    await waitFor(() => {
      expect(frames('N-4').some((f) => f.sync === 'update')).toBe(true);
    });
    expect(screen.queryByText(savedLabel)).toBeNull();
    act(() => {
      getCollabServer().ack(note('N-4').id, MAYA);
    });
    await label(savedLabel);
    // Transitions between Saving and Saved are not announced.
    expect(announcement()).toBe('');
  });

  it('says Offline 5 s after the socket drops, announces it, and returns to Saved', async () => {
    clock.holdReconnect();
    await open('/notes/N-4');
    await bodyReady();
    await settled();
    act(() => {
      getCollabServer().dropSocket(MAYA);
    });
    await label(offlineLabel);
    expect(announcement()).toMatch(/offline/i);
    act(() => {
      clock.releaseReconnect();
    });
    await label(savedLabel);
    await waitFor(() => {
      expect(announcement()).not.toMatch(/offline/i);
    });
    expect(announcement()).not.toBe('');
  });

  it('registers beforeunload only while changes are unsaved', async () => {
    configureMockCollab({ acks: 'manual' });
    const add = vi.spyOn(window, 'addEventListener');
    const remove = vi.spyOn(window, 'removeEventListener');
    const unload = (spy: typeof add) => spy.mock.calls.filter(([type]) => type === 'beforeunload');
    const active = () => unload(add).length - unload(remove).length;
    try {
      await open('/notes/N-4');
      await bodyReady();
      await settled();
      expect(active()).toBe(0);
      typeText('Typed: ');
      await waitFor(() => {
        expect(active()).toBe(1);
      });
      await settled();
      await waitFor(() => {
        expect(active()).toBe(0);
      });
    } finally {
      add.mockRestore();
      remove.mockRestore();
    }
  });

  it('remounts the body when another note opens', async () => {
    const { router } = await open('/notes/N-4');
    await bodyReady();
    await settled();
    const first = proseMirror();
    await act(async () => {
      await router.navigate({ to: '/notes/$key', params: { key: 'N-6' } });
    });
    await waitFor(() => {
      expect(screen.getByText('A short fictional page about weekly sync notes.')).toBeVisible();
    });
    expect(proseMirror()).not.toBe(first);
    expect(frames('N-4').some((f) => f.t === 'leave')).toBe(true);
    expect(frames('N-6').some((f) => f.t === 'join')).toBe(true);
  });

  it('has no Saved/Saving indicator on a trashed page', async () => {
    await open('/notes/N-6');
    await bodyReady();
    act(() => {
      getCollabServer().close(note('N-6').id, 'trashed');
    });
    await screen.findByText('This page is in the trash');
    expect(screen.queryByText(savedLabel)).toBeNull();
    expect(proseMirror()).toBeNull();
  });
});

describe('leaving with unsaved changes (WK2b E2b)', () => {
  const dialog = () =>
    screen.findByRole('dialog', { name: 'Changes on this page are not saved yet' });

  it('flushes a change still in the batch window, waits for the acknowledgement, then navigates', async () => {
    configureMockCollab({ flushMs: 50 });
    const user = userEvent.setup();
    const { router } = await open('/notes/N-4');
    await bodyReady();
    await settled();
    typeText('Typed: ');
    const tree = await screen.findByRole('tree', { name: 'Pages' });
    const row = await within(tree).findByRole('treeitem', { name: 'Weekly sync notes' });
    await user.click(within(row).getByRole('link', { name: 'Weekly sync notes' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/notes/N-6');
    });
    expect(serverMarkdown('N-4')).toContain('Typed: The new pricing page');
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('asks after the wait when no acknowledgement comes; Stay keeps the page, Leave anyway goes', async () => {
    configureMockCollab({ acks: 'manual' });
    const user = userEvent.setup();
    const { router } = await open('/notes/N-4');
    await bodyReady();
    await settled();
    typeText('Typed: ');
    const first = proseMirror();
    act(() => {
      void router.navigate({ to: '/notes/$key', params: { key: 'N-6' } });
    });
    const box = await dialog();
    expect(within(box).getByText(/unsaved changes will be lost/i)).toBeVisible();
    await waitFor(() => {
      expect(within(box).getByRole('button', { name: 'Stay' })).toHaveFocus();
    });
    await user.click(within(box).getByRole('button', { name: 'Stay' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(router.state.location.pathname).toBe('/notes/N-4');
    expect(proseMirror()).toBe(first);
    expect(editor().getText()).toContain('Typed: ');
    act(() => {
      void router.navigate({ to: '/notes/$key', params: { key: 'N-6' } });
    });
    await user.click(await within(await dialog()).findByRole('button', { name: 'Leave anyway' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/notes/N-6');
    });
  });

  it('never lets the navigation through when the socket drops while it waits', async () => {
    configureMockCollab({ acks: 'manual' });
    const { router } = await open('/notes/N-4');
    await bodyReady();
    await settled();
    typeText('Typed: ');
    await waitFor(() => {
      expect(frames('N-4').some((f) => f.sync === 'update')).toBe(true);
    });
    act(() => {
      void router.navigate({ to: '/notes/$key', params: { key: 'N-6' } });
    });
    act(() => {
      getCollabServer().dropSocket(MAYA);
    });
    await dialog();
    expect(router.state.location.pathname).toBe('/notes/N-4');
    expect(editor().getText()).toContain('Typed: ');
  });

  it('blocks switching notes while edits made offline are unsaved', async () => {
    clock.holdReconnect();
    const user = userEvent.setup();
    const { router } = await open('/notes/N-6');
    await bodyReady();
    await settled('N-6');
    act(() => {
      getCollabServer().dropSocket(MAYA);
    });
    typeText('Offline: ');
    await label(offlineLabel);
    act(() => {
      void router.navigate({ to: '/notes/$key', params: { key: 'N-4' } });
    });
    await user.click(await within(await dialog()).findByRole('button', { name: 'Stay' }));
    expect(router.state.location.pathname).toBe('/notes/N-6');
    expect(editor().getText()).toContain('Offline: ');
  });

  it('lets a peek open without blocking and keeps the body mounted', async () => {
    configureMockCollab({ acks: 'manual' });
    const { router } = await open('/notes/N-4');
    await bodyReady();
    await settled();
    typeText('Typed: ');
    const first = proseMirror();
    await act(async () => {
      await router.navigate({ to: '.', search: { peek: 'N-6' } } as never);
    });
    expect(router.state.location.search).toMatchObject({ peek: 'N-6' });
    expect(
      screen.queryByRole('dialog', { name: 'Changes on this page are not saved yet' }),
    ).toBeNull();
    expect(proseMirror()).toBe(first);
  });

  it('does not block when everything is saved', async () => {
    const { router } = await open('/notes/N-4');
    await bodyReady();
    await settled();
    await act(async () => {
      await router.navigate({ to: '/notes/$key', params: { key: 'N-6' } });
    });
    expect(router.state.location.pathname).toBe('/notes/N-6');
  });
});

describe('Editing now (WK2b E3)', () => {
  it('lists the other people by name and drops them with their awareness', async () => {
    await open('/notes/N-4');
    await bodyReady();
    const id = note('N-4').id;
    act(() => {
      getCollabServer().setAwareness(id, 4242, { user: { id: 'u-tom', name: 'Tom Becker' } });
    });
    const region = await screen.findByRole('group', { name: 'Editing now' });
    expect(within(region).getByText('Tom Becker')).toBeVisible();
    act(() => {
      getCollabServer().setAwareness(id, 4242, null);
    });
    await waitFor(() => {
      expect(screen.queryByText('Tom Becker')).toBeNull();
    });
    expect(screen.queryByRole('group', { name: 'Editing now' })).toBeNull();
  });

  it('shows an agent with its mark, name and a link to its ref, after the people', async () => {
    await open('/notes/N-4');
    await bodyReady();
    const id = note('N-4').id;
    act(() => {
      getCollabServer().setAwareness(id, 7001, {
        user: { id: 'agent:th-4', name: 'Claude Code', agent: { ref: 'TH-4' } },
      });
      getCollabServer().setAwareness(id, 4242, { user: { id: 'u-tom', name: 'Tom Becker' } });
    });
    const region = await screen.findByRole('group', { name: 'Editing now' });
    const link = await within(region).findByRole('link', { name: 'TH-4' });
    expect(link).toHaveAttribute('href', '/r/TH-4');
    expect(within(region).getByRole('img', { name: 'Claude Code' })).toBeVisible();
    const text = region.textContent;
    expect(text.indexOf('Tom Becker')).toBeLessThan(text.indexOf('Claude Code'));
  });

  it('marks an agent by its own logo only when its name says which agent it is (D4: a logo names only its agent)', async () => {
    await open('/notes/N-4');
    await bodyReady();
    const id = note('N-4').id;
    act(() => {
      // The server names an agent "<provider> <ref>"; a token carries no provider yet ("unknown").
      getCollabServer().setAwareness(id, 7001, {
        user: { id: 'agent:th-4', name: 'claude_code TH-4', agent: { ref: 'TH-4' } },
      });
      getCollabServer().setAwareness(id, 7002, {
        user: { id: 'agent:th-5', name: 'unknown TH-5', agent: { ref: 'TH-5' } },
      });
    });
    const region = await screen.findByRole('group', { name: 'Editing now' });
    await within(region).findByRole('link', { name: 'TH-5' });
    expect(within(region).getAllByRole('img', { name: 'Claude Code' })).toHaveLength(1);
    expect(within(region).getByRole('img', { name: 'Agent' })).toHaveAttribute(
      'data-agent',
      'fallback',
    );
  });
});

describe('access and closed states (WK2b E4)', () => {
  it('shows a viewer a read-only page without an indicator or unload warning', async () => {
    getCollabServer().setRole(note('N-4').id, MAYA, 'viewer');
    await open('/notes/N-4');
    expect(await screen.findByText('You can view this page')).toBeVisible();
    await waitFor(() => {
      expect(proseMirror()?.getAttribute('contenteditable')).toBe('false');
    });
    expect(screen.queryByText(savedLabel)).toBeNull();
    expect(screen.queryByText(savingLabel)).toBeNull();
  });

  it('turns read-only when the role drops mid-session', async () => {
    await open('/notes/N-4');
    await bodyReady();
    await settled();
    act(() => {
      getCollabServer().setRole(note('N-4').id, MAYA, 'viewer');
    });
    expect(await screen.findByText('You can view this page')).toBeVisible();
    expect(proseMirror()?.getAttribute('contenteditable')).toBe('false');
    expect(screen.queryByText(savedLabel)).toBeNull();
  });

  it('gives the reasons for read-only joins', async () => {
    await open('/notes/N-4');
    await bodyReady();
    await settled();
    act(() => {
      getCollabServer().sendControl(MAYA, note('N-4').id, { t: 'read_only', reason: 'too_large' });
    });
    expect(
      await screen.findByText('This page is over the size limit and is read-only'),
    ).toBeVisible();
    act(() => {
      getCollabServer().sendControl(MAYA, note('N-4').id, { t: 'read_only', reason: 'disabled' });
    });
    expect(await screen.findByText('Notes is turned off')).toBeVisible();
  });

  it('rebuilds the document from the server when the role drops with unacknowledged frames', async () => {
    configureMockCollab({ acks: 'manual' });
    await open('/notes/N-4');
    await bodyReady();
    await settled();
    typeText('Lost: ');
    await waitFor(() => {
      expect(frames('N-4').some((f) => f.sync === 'update')).toBe(true);
    });
    const first = proseMirror();
    act(() => {
      getCollabServer().setRole(note('N-4').id, MAYA, 'viewer');
    });
    expect(
      await screen.findByText(
        'Your access changed. Changes that were not saved yet were not kept.',
      ),
    ).toBeVisible();
    await waitFor(() => {
      expect(proseMirror()).not.toBe(first);
      expect(proseMirror()?.textContent).toContain('The new pricing page');
    });
    // The server's document, whatever it kept of the unacknowledged frame, is what the page shows.
    const kept = serverMarkdown('N-4').includes('Lost: ');
    expect(proseMirror()?.textContent.includes('Lost: ')).toBe(kept);
    expect(proseMirror()?.getAttribute('contenteditable')).toBe('false');
  });

  it('does the same when the downgrade arrives while a keystroke waits in the batch window', async () => {
    await open('/notes/N-4');
    await bodyReady();
    await settled();
    clock.holdBatch();
    typeText('Lost: ');
    act(() => {
      getCollabServer().setRole(note('N-4').id, MAYA, 'viewer');
    });
    expect(
      await screen.findByText(
        'Your access changed. Changes that were not saved yet were not kept.',
      ),
    ).toBeVisible();
    await waitFor(() => {
      expect(proseMirror()?.textContent).toContain('The new pricing page');
      expect(proseMirror()?.textContent).not.toContain('Lost: ');
    });
    expect(serverMarkdown('N-4')).not.toContain('Lost: ');
  });

  it('does the same for an edit made offline and a reconnect as a viewer', async () => {
    clock.holdReconnect();
    await open('/notes/N-4');
    await bodyReady();
    await settled();
    act(() => {
      getCollabServer().dropSocket(MAYA);
    });
    typeText('Lost: ');
    await label(offlineLabel);
    getCollabServer().setRole(note('N-4').id, MAYA, 'viewer');
    act(() => {
      clock.releaseReconnect();
    });
    expect(
      await screen.findByText(
        'Your access changed. Changes that were not saved yet were not kept.',
      ),
    ).toBeVisible();
    await waitFor(() => {
      expect(proseMirror()?.textContent).toContain('The new pricing page');
      expect(proseMirror()?.textContent).not.toContain('Lost: ');
    });
  });

  it('becomes editable when a viewer is promoted, and then saves', async () => {
    getCollabServer().setRole(note('N-4').id, MAYA, 'viewer');
    await open('/notes/N-4');
    await screen.findByText('You can view this page');
    act(() => {
      getCollabServer().setRole(note('N-4').id, MAYA, 'editor');
    });
    await waitFor(() => {
      expect(proseMirror()?.getAttribute('contenteditable')).toBe('true');
    });
    expect(screen.queryByText('You can view this page')).toBeNull();
    typeText('Promoted: ');
    await label(savedLabel);
    await waitFor(() => {
      expect(serverMarkdown('N-4')).toContain('Promoted: ');
    });
  });

  it('follows a role change the space list has not seen yet (the list still says viewer, the leader says editor)', async () => {
    // The space list says viewer when the page opens; a membership change publishes no realtime
    // event, so only the leader's `joined` knows Maya became an editor (real server, WK2b H2).
    const space = mockNotes.spaces.get(note('N-4').spaceId);
    if (!space) throw new Error('no space');
    space.default_role = 'viewer';
    space.members.delete(MAYA);
    getCollabServer().setRole(note('N-4').id, MAYA, 'viewer');
    await open('/notes/N-4');
    await screen.findByText('You can view this page');
    act(() => {
      getCollabServer().setRole(note('N-4').id, MAYA, 'editor');
    });
    await waitFor(() => {
      expect(proseMirror()?.getAttribute('contenteditable')).toBe('true');
    });
    expect(screen.queryByText('You can view this page')).toBeNull();
    typeText('Promoted: ');
    await label(savedLabel);
  });

  it.each([
    ['removed', 'You no longer have access to this page'],
    ['not_found', 'This page no longer exists'],
    ['disabled', 'Notes is turned off'],
  ] as const)('shows the terminal close %s in place of the body', async (reason, text) => {
    await open('/notes/N-4');
    await bodyReady();
    await settled();
    act(() => {
      getCollabServer().close(note('N-4').id, reason);
    });
    expect(await screen.findByText(text)).toBeVisible();
    await waitFor(() => {
      expect(proseMirror()).toBeNull();
    });
    expect(screen.queryByText(savedLabel)).toBeNull();
    expect(
      screen.queryByText('Changes you made in the last few seconds were not saved.'),
    ).toBeNull();
  });

  it('adds the lost-changes line when frames were unacknowledged at the close', async () => {
    configureMockCollab({ acks: 'manual' });
    await open('/notes/N-4');
    await bodyReady();
    await settled();
    typeText('Lost: ');
    await waitFor(() => {
      expect(frames('N-4').some((f) => f.sync === 'update')).toBe(true);
    });
    act(() => {
      getCollabServer().close(note('N-4').id, 'removed');
    });
    expect(await screen.findByText('You no longer have access to this page')).toBeVisible();
    expect(
      screen.getByText('Changes you made in the last few seconds were not saved.'),
    ).toBeVisible();
  });

  it('shows the trashed state with Restore when the socket says trashed', async () => {
    await open('/notes/N-4');
    await bodyReady();
    act(() => {
      getCollabServer().close(note('N-4').id, 'trashed');
    });
    expect(await screen.findByText('This page is in the trash')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Restore' })).toBeEnabled();
    expect(proseMirror()).toBeNull();
  });

  it('answers a trashed page like a missing one (the server reads live pages only, 404)', async () => {
    // `GET /notes/{key}` is a 404 for a trashed page (WK2a `Life::Live`); a person who opens its
    // link sees the same message as for a page they cannot read, with the way back.
    note('N-4').deletedAt = new Date().toISOString();
    await open('/notes/N-4');
    expect(await screen.findByText('Page not found')).toBeVisible();
    expect(screen.getByRole('link', { name: 'Back to notes' })).toBeVisible();
    expect(proseMirror()).toBeNull();
  });

  it('refetches the note when the session ended, so the shell can sign the user out', async () => {
    await open('/notes/N-4');
    await bodyReady();
    await settled();
    let fetched = 0;
    const count = ({ request }: { request: Request }) => {
      if (new URL(request.url).pathname === '/api/v1/notes/N-4') fetched += 1;
    };
    msw.events.on('request:start', count);
    try {
      act(() => {
        getCollabServer().closeSocket(MAYA, 4401);
      });
      await waitFor(() => {
        expect(fetched).toBeGreaterThan(0);
      });
    } finally {
      msw.events.removeListener('request:start', count);
    }
  });

  it('shows a non-blocking notice for the large-page warning', async () => {
    await open('/notes/N-4');
    await bodyReady();
    act(() => {
      getCollabServer().sendControl(MAYA, note('N-4').id, { t: 'warning', reason: 'large' });
    });
    expect(await screen.findByText(/This page is getting large/)).toBeVisible();
    expect(editor().isEditable).toBe(true);
  });
});
