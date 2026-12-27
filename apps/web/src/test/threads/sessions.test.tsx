import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { clearClientState } from '@/data/session';
import { commitChange } from '@/mocks/realtime';
import { resetMockProjects, setIsolation } from '@/mocks/projects';
import { advanceMockThread, mockThreads, type ThreadRecord } from '@/mocks/threads';
import { mockBootstrap } from '@/shell/mocks/user';
import { initProjects, resetProjects, setCommittedSlug } from '@/shell/projects/store';
import { mockPhone } from '../phone';
import { open, queryClient, setupThreadsWorld, startRealtime } from './harness';

/*
 * The Sessions layout and the list (AG6b C1): which thread /threads opens, the empty state, the
 * groups and rows, selection from the URL, "Show more", and how the list and the detail share the
 * entity cache (D4: summary rows, step updates over realtime).
 */
setupThreadsWorld();
afterEach(async () => {
  vi.useRealTimers();
  // The composer's draft lives for the session (`?from=` fills it); a sign-out empties it.
  await clearClientState();
});

const list = () => screen.findByRole('navigation', { name: 'Threads' });
const group = async (name: string) => within(await list()).findByRole('group', { name });
/** Opens the collapsed Done group (the mockup's `thFinOpen`) and returns it. */
async function openDone(user: ReturnType<typeof userEvent.setup>): Promise<HTMLElement> {
  const done = await group('Done');
  await user.click(within(done).getByRole('button', { name: /^Done/ }));
  return done;
}
const rowOf = (scope: HTMLElement, title: RegExp | string) =>
  within(scope).getByRole('link', { name: title });

/** More finished threads, cloned from TH-3 (newest first by creation time). */
function addFinished(count: number): void {
  const template = mockThreads.threads.get('TH-3');
  if (!template) throw new Error('fixture TH-3');
  for (let n = 0; n < count; n++) {
    const number = 100 + n;
    const copy: ThreadRecord = structuredClone(template);
    copy.thread.key = `TH-${String(number)}`;
    copy.thread.id = `0192f3a0-0000-7000-8000-${String(number).padStart(12, '0')}`;
    copy.thread.title = `Older finished thread ${String(n + 1)}`;
    copy.thread.created_at = new Date(Date.UTC(2026, 8, 1, 0, 0, 0) - n * 60_000).toISOString();
    mockThreads.threads.set(copy.thread.key, copy);
  }
}

describe('the current project (PJ5)', () => {
  afterEach(() => {
    resetProjects();
    resetMockProjects();
  });

  it('lists only the threads of the current project', async () => {
    setIsolation(true);
    initProjects({
      ...mockBootstrap,
      isolation: true,
      projects: [
        { id: 'p-halcyon', slug: 'halcyon', name: 'Halcyon', role: 'member', modules: [] },
      ],
    });
    setCommittedSlug('halcyon');
    await open('/threads/TH-9');
    const openGroup = await group('Threads');
    await waitFor(() => {
      expect(rowOf(openGroup, /Fix the broken links in the docs/)).toBeVisible();
    });
    expect(rowOf(openGroup, /Interim read on AB-14 pricing test/)).toBeVisible();
    expect(
      within(openGroup).queryByRole('link', { name: /Quality Check: failing tests/ }),
    ).toBeNull();
  });
});

describe('/threads', () => {
  it('shows the composer and stays: it does not hand over to the latest open thread', async () => {
    const { router } = await open('/threads');
    expect(await screen.findByRole('textbox', { name: 'Message for a new thread' })).toBeVisible();
    expect(router.state.location.pathname).toBe('/threads');
    // The list is still there, and New thread is its selected entry.
    expect(await screen.findByRole('button', { name: 'New thread' })).toHaveAttribute(
      'aria-current',
      'page',
    );
    expect(screen.queryByRole('complementary', { name: 'Thread info' })).toBeNull();
  });

  it('redirects ?new=1 to /threads and links the task, then drops the params', async () => {
    const { router } = await open('/threads?new=1&task=T-1');
    expect(await screen.findByText('Prepare the product demo')).toBeVisible();
    await waitFor(() => {
      expect(router.state.location.search).toEqual({});
    });
    expect(router.state.location.pathname).toBe('/threads');
    expect(router.history.length).toBe(1);
  });

  it('redirects ?new=1 on a thread to /threads, keeping the task and its title', async () => {
    const { router } = await open('/threads/TH-1?new=1&task=T-205&title=Quality%20Check');
    expect(await screen.findByText('Quality Check')).toBeVisible();
    expect(screen.getByText('T-205')).toBeVisible();
    expect(router.state.location.pathname).toBe('/threads');
  });

  it('keeps the list filters and ?from= when it redirects ?new=1, dropping only new', async () => {
    const { router } = await open('/threads?new=1&owner=me&agent=claude');
    expect(await screen.findByRole('textbox', { name: 'Message for a new thread' })).toBeVisible();
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ owner: 'me', agent: ['claude'] });
    });
    expect(router.state.location.pathname).toBe('/threads');
  });

  it('redirects ?new=1&from= on a thread to /threads and prefills the composer', async () => {
    const source = mockThreads.threads.get('TH-1')?.thread;
    if (!source) throw new Error('fixture TH-1');
    const { router } = await open('/threads/TH-2?new=1&from=TH-1&owner=me');
    const box = await screen.findByRole('textbox', { name: 'Message for a new thread' });
    await waitFor(() => {
      expect(box).toHaveValue(source.goal);
    });
    expect(router.state.location.pathname).toBe('/threads');
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ owner: 'me' });
    });
  });

  it('prefills the composer from ?from=TH-1 and drops the param', async () => {
    const source = mockThreads.threads.get('TH-1')?.thread;
    if (!source) throw new Error('fixture TH-1');
    const { router } = await open('/threads?from=TH-1');
    const box = await screen.findByRole('textbox', { name: 'Message for a new thread' });
    await waitFor(() => {
      expect(box).toHaveValue(source.goal);
    });
    await waitFor(() => {
      expect(router.state.location.search).toEqual({});
    });
    if (source.task) expect(screen.getByText(source.task.ref)).toBeVisible();
  });

  it('drops a ?from= that is not a thread key', async () => {
    const { router } = await open('/threads?from=nonsense');
    expect(await screen.findByRole('textbox', { name: 'Message for a new thread' })).toHaveValue(
      '',
    );
    expect(router.state.location.search).toEqual({});
  });
});

describe('on a phone', () => {
  let restore: (() => void) | undefined;
  afterEach(() => {
    restore?.();
    restore = undefined;
  });

  it('keeps /threads as the list step, with no composer', async () => {
    restore = mockPhone();
    await open('/threads');
    expect(await list()).toBeVisible();
    expect(screen.queryByRole('textbox', { name: 'Message for a new thread' })).toBeNull();
  });

  // The recovery link of a missing start branch (`SystemCards`) and a task link open the composer
  // step too; the step stays once the composer has taken the params off the URL.
  it('opens the composer step from /threads?from=TH-1, prefilled, under a header with Back', async () => {
    const source = mockThreads.threads.get('TH-1')?.thread;
    if (!source) throw new Error('fixture TH-1');
    restore = mockPhone();
    const { router } = await open('/threads?from=TH-1');
    const box = await screen.findByRole('textbox', { name: 'Message for a new thread' });
    await waitFor(() => {
      expect(box).toHaveValue(source.goal);
    });
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ new: 1 });
    });
    expect(screen.getByRole('textbox', { name: 'Message for a new thread' })).toBe(box);
    expect(screen.getByRole('heading', { name: 'New thread' })).toBeVisible();
    expect(screen.getByRole('link', { name: 'Back to threads' })).toBeVisible();
    expect(screen.queryByRole('navigation', { name: 'Threads' })).toBeNull();
  });

  it('opens the composer step from /threads?task=T-1, with the task linked', async () => {
    restore = mockPhone();
    const { router } = await open('/threads?task=T-1');
    expect(await screen.findByText('Prepare the product demo')).toBeVisible();
    expect(screen.getByRole('textbox', { name: 'Message for a new thread' })).toBeVisible();
    await waitFor(() => {
      expect(router.state.location.search).toEqual({ new: 1 });
    });
    expect(screen.getByRole('heading', { name: 'New thread' })).toBeVisible();
    expect(screen.queryByRole('navigation', { name: 'Threads' })).toBeNull();
  });

  it('shows the composer step at /threads?new=1, under a header with Back', async () => {
    const user = userEvent.setup();
    restore = mockPhone();
    const { router } = await open('/threads?new=1');
    expect(await screen.findByRole('textbox', { name: 'Message for a new thread' })).toBeVisible();
    expect(screen.getByRole('heading', { name: 'New thread' })).toBeVisible();
    expect(screen.queryByRole('navigation', { name: 'Threads' })).toBeNull();
    await user.click(screen.getByRole('link', { name: 'Back to threads' }));
    expect(await list()).toBeVisible();
    expect(router.state.location.pathname).toBe('/threads');
    expect(router.state.location.search).toEqual({});
  });
});

describe('the list', () => {
  it('has New thread and the filter at the top of the list column, and no hint sentence', async () => {
    await open('/threads/TH-1');
    const nav = await list();
    const button = await screen.findByRole('button', { name: 'New thread' });
    expect(button).toBeVisible();
    expect(nav.contains(button)).toBe(true);
    expect(within(nav).getByRole('button', { name: 'Filter threads' })).toBeVisible();
    expect(nav.firstElementChild).toContainElement(button);
    // A thread is open, so New thread is not the selected entry.
    expect(button).not.toHaveAttribute('aria-current');
    expect(screen.queryByText(/Each thread gets its own VM with the wrapt, your repos/)).toBeNull();
  });

  it('opens the composer from New thread, and with c', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads/TH-1');
    await user.click(await screen.findByRole('button', { name: 'New thread' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/threads');
    });
    expect(await screen.findByRole('textbox', { name: 'Message for a new thread' })).toBeVisible();
    await act(async () => {
      await router.navigate({ to: '/threads/$key', params: { key: 'TH-1' } });
    });
    await screen.findByRole('button', { name: 'New thread' });
    await user.keyboard('c');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/threads');
    });
  });

  it('groups Threads and a collapsed Done, with failed threads under Done', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    const opened = await group('Threads');
    for (const title of [
      /Summarise last week/,
      /Add a retry button/,
      /Fix the broken links/,
      /Quality Check/,
      /Interim read/,
      /Recorder bot/,
      /Release notes/,
    ])
      expect(rowOf(opened, title)).toBeVisible();
    expect(within(opened).queryByRole('link', { name: /CRM enrichment/ })).toBeNull();
    // Done is collapsed, with the count of done and failed threads.
    const done = await group('Done');
    const toggle = within(done).getByRole('button', { name: /^Done/ });
    await waitFor(() => {
      expect(toggle).toHaveTextContent('3');
    });
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    expect(within(done).queryAllByRole('link')).toHaveLength(0);
    await user.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    for (const title of [/CRM enrichment/, /Webinar landing/, /Weekly pipeline digest/])
      expect(await within(done).findByRole('link', { name: title })).toBeVisible();
    expect(within(await list()).queryByText(/^(Open|Finished)$/)).toBeNull();
  });

  it('shows the agent mark, title, owner avatar and status glyph on a row, and no pill', async () => {
    await open('/threads/TH-1');
    const row = rowOf(await group('Threads'), /Quality Check/);
    expect(within(row).getByText('Quality Check: failing tests in PR comment')).toBeVisible();
    expect(within(row).getByTitle('Maya Lind')).toBeVisible();
    expect(within(row).getByRole('img', { name: 'Claude Code' })).toBeInTheDocument();
    expect(within(row).getByRole('img', { name: 'Working' })).toHaveAttribute('title', 'Working');
    // One line: no task key, no account, no pill text.
    expect(within(row).queryByText('T-205')).toBeNull();
    // A person's name, never the id.
    expect(row).not.toHaveTextContent('0192f3a0');
    const codex = rowOf(await group('Threads'), /Interim read/);
    expect(within(codex).getByRole('img', { name: 'Codex' })).toBeInTheDocument();
    expect(within(codex).getByTitle('Tom Becker')).toBeVisible();
    const waiting = rowOf(await group('Threads'), /Fix the broken links/);
    expect(within(waiting).getByRole('img', { name: 'Waiting for you' })).toBeVisible();
    // A waiting row is bolder.
    expect(within(waiting).getByText(/Fix the broken links/)).toHaveClass('font-semibold');
    expect(within(row).getByText(/Quality Check:/)).not.toHaveClass('font-semibold');
  });

  it('names the other states in the glyph tooltip', async () => {
    const user = userEvent.setup();
    await open('/threads/TH-1');
    const opened = await group('Threads');
    expect(
      within(rowOf(opened, /Add a retry button/)).getByRole('img', { name: 'Starting' }),
    ).toBeVisible();
    expect(
      within(rowOf(opened, /Summarise last week/)).getByRole('img', { name: 'Queued' }),
    ).toBeVisible();
    expect(
      within(rowOf(opened, /Release notes/)).getByRole('img', { name: 'Suspended' }),
    ).toBeVisible();
    expect(within(rowOf(opened, /Interim read/)).getByRole('img', { name: 'Idle' })).toBeVisible();
    expect(
      within(rowOf(opened, /Release notes/)).getByRole('img', { name: 'Suspended' }),
    ).toHaveAttribute('data-glyph', 'idle');
    const done = await openDone(user);
    expect(
      within(await within(done).findByRole('link', { name: /Webinar landing/ })).getByRole('img', {
        name: 'Done: PR #409 merged to staging',
      }),
    ).toHaveAttribute('data-glyph', 'none');
    const failed = within(await within(done).findByRole('link', { name: /CRM enrichment/ }));
    expect(
      failed.getByRole('img', {
        name: 'Failed: The Wrapt GitHub App cannot access acme-crm.',
      }),
    ).toHaveAttribute('data-glyph', 'failed');
  });

  it('truncates a long title on one line and keeps it in the row name', async () => {
    await open('/threads/TH-1');
    const title = within(rowOf(await group('Threads'), /Quality Check/)).getByText(
      /Quality Check:/,
    );
    expect(title).toHaveClass('truncate');
  });

  it('marks the open thread from the URL and follows a click', async () => {
    const user = userEvent.setup();
    const { router } = await open('/threads/TH-2');
    const opened = await group('Threads');
    expect(rowOf(opened, /Interim read/)).toHaveAttribute('aria-current', 'page');
    expect(rowOf(opened, /Quality Check/)).not.toHaveAttribute('aria-current');
    expect(rowOf(opened, /Quality Check/)).toHaveAttribute('href', '/threads/TH-1');
    await user.click(rowOf(opened, /Quality Check/));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/threads/TH-1');
    });
    expect(rowOf(await group('Threads'), /Quality Check/)).toHaveAttribute('aria-current', 'page');
    expect(rowOf(await group('Threads'), /Interim read/)).not.toHaveAttribute('aria-current');
  });

  it('marks a selected row with the selected tint and no accent border (mockup .th-row.on)', async () => {
    await open('/threads/TH-1');
    const row = rowOf(await group('Threads'), /Quality Check/);
    expect(row).toHaveAttribute('aria-current', 'page');
    expect(row.closest('[data-slot="thread-row"]')).toHaveClass('bg-selected');
    expect(row.className).not.toContain('border-l-accent');
  });

  it('pages Done with Show more, one query per cursor', async () => {
    addFinished(45);
    const user = userEvent.setup();
    await open('/threads/TH-1');
    const done = await openDone(user);
    await within(done).findByText('Older finished thread 1');
    expect(within(done).getAllByRole('link')).toHaveLength(20);
    expect(within(done).queryByText('Older finished thread 20')).toBeNull();
    await user.click(within(done).getByRole('button', { name: 'Show more' }));
    await within(done).findByText('Older finished thread 20');
    expect(within(done).getAllByRole('link')).toHaveLength(40);
    const pages = queryClient
      .getQueryCache()
      .findAll({ queryKey: ['threads', 'list', 'threads'] })
      .map((q) => q.queryKey[3] as { group: string; cursor?: string })
      .filter((p) => p.group === 'finished');
    expect(pages).toHaveLength(2);
    expect(pages.filter((p) => p.cursor !== undefined)).toHaveLength(1);
    await user.click(within(done).getByRole('button', { name: 'Show more' }));
    await within(done).findByText('Older finished thread 42');
    expect(within(done).queryByRole('button', { name: 'Show more' })).toBeNull();
  });

  it('keeps Done open with the pages already shown when another thread is opened', async () => {
    addFinished(25);
    const user = userEvent.setup();
    const { router } = await open('/threads/TH-1');
    const done = await openDone(user);
    await within(done).findByText('Older finished thread 1');
    await user.click(within(done).getByRole('button', { name: 'Show more' }));
    await within(done).findByText('Older finished thread 20');
    await user.click(rowOf(await group('Threads'), /Interim read/));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/threads/TH-2');
    });
    await within(await group('Done')).findByText('Older finished thread 20');
  });
});

describe('realtime and the shared cache (D4)', () => {
  it('refetches the list when collection:threads changes', async () => {
    startRealtime();
    await open('/threads/TH-1');
    expect(await screen.findByText('Interim read on AB-14 pricing test')).toBeVisible();
    const rec = mockThreads.threads.get('TH-2');
    if (!rec) throw new Error('fixture TH-2');
    rec.thread.title = 'Interim read, renamed elsewhere';
    rec.thread.version += 1;
    act(() => {
      commitChange(['collection:threads'], {
        ref: 'TH-2',
        event_type: 'threads.thread.updated',
        op: 'updated',
        version: rec.thread.version,
      });
    });
    expect(await screen.findByText('Interim read, renamed elsewhere')).toBeVisible();
  });

  it('keeps the detail fields of the open thread when the list refreshes (partial rows)', async () => {
    startRealtime();
    await open('/threads/TH-1');
    await screen.findByRole('heading', { name: /Quality Check/ });
    const before = queryClient.getQueryData<{ members: unknown[]; steps: unknown[] }>([
      'threads',
      'entity',
      'TH-1',
    ]);
    expect(before?.members.length).toBeGreaterThan(0);
    expect(before?.steps.length).toBeGreaterThan(0);
    // Another thread changes: every list refetches; TH-1's row comes back as a summary.
    const other = mockThreads.threads.get('TH-2');
    if (!other) throw new Error('fixture TH-2');
    other.thread.title = 'Renamed';
    other.thread.version += 1;
    act(() => {
      commitChange(['collection:threads'], { ref: 'TH-2', op: 'updated' });
    });
    await screen.findByText('Renamed');
    const after = queryClient.getQueryData<{ members: unknown[]; steps: unknown[] }>([
      'threads',
      'entity',
      'TH-1',
    ]);
    expect(after?.members).toEqual(before?.members);
    expect(after?.steps).toEqual(before?.steps);
  });

  it('refetches the detail when a summary row carries a newer version', async () => {
    startRealtime();
    await open('/threads/TH-1');
    await screen.findByRole('heading', { name: /Quality Check/ });
    const rec = mockThreads.threads.get('TH-1');
    if (!rec) throw new Error('fixture TH-1');
    rec.thread.title = 'Quality Check, new title';
    rec.thread.goal = 'A goal only the detail carries';
    rec.thread.version += 1;
    // Only the collection topic: the entity topic is not signalled.
    act(() => {
      commitChange(['collection:threads'], { ref: 'TH-1', op: 'updated' });
    });
    expect(await screen.findByRole('heading', { name: 'Quality Check, new title' })).toBeVisible();
    await waitFor(() => {
      expect(
        queryClient.getQueryData<{ goal: string; version: number }>(['threads', 'entity', 'TH-1'])
          ?.goal,
      ).toBe('A goal only the detail carries');
    });
  });

  it('shows a step that advanced without a status change from the realtime update, no polling', async () => {
    startRealtime();
    await open('/threads/TH-8');
    await screen.findByRole('heading', { name: /Add a retry button/ });
    const stepStates = () =>
      queryClient
        .getQueryData<{ status: string; steps: { state: string }[] }>(['threads', 'entity', 'TH-8'])
        ?.steps.map((s) => s.state);
    const before = stepStates();
    expect(before).toContain('running');
    act(() => {
      expect(advanceMockThread('TH-8')).toBe(true);
    });
    expect(mockThreads.threads.get('TH-8')?.thread.status).toBe('provisioning');
    await waitFor(() => {
      expect(stepStates()).not.toEqual(before);
    });
    expect(
      queryClient.getQueryData<{ status: string }>(['threads', 'entity', 'TH-8'])?.status,
    ).toBe('provisioning');
  });
});

describe('the frame (D3)', () => {
  it('lays out 272 px | 1fr without the panel, 248 px below 1240 px, one column under 861 px', async () => {
    await open('/threads/TH-1');
    await list();
    const frame = document.querySelector<HTMLElement>('[data-slot="threads-frame"]');
    expect(frame).not.toBeNull();
    const tokens = (frame?.className ?? '').split(/\s+/);
    expect(tokens).toContain('grid-cols-[minmax(0,1fr)]');
    expect(tokens).toContain('min-[861px]:grid-cols-[248px_minmax(0,1fr)]');
    expect(tokens).toContain('min-[1240px]:grid-cols-[272px_minmax(0,1fr)]');
    expect(tokens.join(' ')).not.toContain('_300px');
  });

  it('adds the third column when the Info panel is open: 272 | 1fr | 300, or 248 | 1fr | 280', async () => {
    await open('/threads/TH-1?info=1');
    await screen.findByRole('complementary', { name: 'Thread info' });
    const frame = document.querySelector<HTMLElement>('[data-slot="threads-frame"]');
    const tokens = (frame?.className ?? '').split(/\s+/);
    expect(tokens).toContain('min-[861px]:grid-cols-[248px_minmax(0,1fr)_280px]');
    expect(tokens).toContain('min-[1240px]:grid-cols-[272px_minmax(0,1fr)_300px]');
  });

  it('has no Info panel until it is opened', async () => {
    await open('/threads/TH-1');
    expect(await screen.findByRole('region', { name: 'Conversation' })).toBeVisible();
    expect(screen.queryByRole('complementary')).toBeNull();
  });

  it('says so when the thread does not exist', async () => {
    await open('/threads/TH-999');
    expect(await screen.findByText('This thread was not found.')).toBeVisible();
  });

  it('shows no subtitle with the open count and the free accounts', async () => {
    await open('/threads/TH-1');
    await screen.findByRole('region', { name: 'Conversation' });
    expect(screen.queryByText(/\d+ open · \d+ accounts? free/)).toBeNull();
  });
});
