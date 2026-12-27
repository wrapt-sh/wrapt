import { screen, waitFor, within } from '@testing-library/react';
import { userEvent } from 'vitest/browser';
import { http, HttpResponse } from 'msw';
import { worker } from '@/mocks/browser';
import { afterAll, afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { extractHandles, mockComments, resetMockComments } from '@/mocks/comments';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockInbox, resetMockInbox } from '@/mocks/inbox';
import { resetMockTasks } from '@/mocks/tasks';
import { COMMENT_DRAFTS_KEY } from '@/shell/prefs';
import { resetWorld, startApp, stopAllApps } from '@/test/journeys/widget-app';

const maya = required(MOCK_USERS.find((person) => person.user.handle === '@maya')).user.id;
const tom = required(MOCK_USERS.find((person) => person.user.handle === '@tom')).user.id;
const mod = /Mac/.test(navigator.platform) ? 'Meta' : 'Control';
const writes = () => mockComments.requests.filter((request) => request.method !== 'GET');
const idleCallbacks: IdleRequestCallback[] = [];

beforeEach(async () => {
  await resetWorld(tom);
  resetMockTasks();
  resetMockComments();
  resetMockInbox();
  worker.use(
    http.get('/api/v1/search', () =>
      HttpResponse.json({
        groups: [
          {
            kind: 'task',
            total_estimate: 1,
            next_cursor: null,
            items: [
              {
                ref: 'T-1',
                kind: 'task',
                title: 'Prepare the product demo',
                highlights: { title: [], snippet: [] },
                chip: { status: null },
              },
            ],
          },
        ],
        next_cursor: null,
        truncated: false,
      }),
    ),
  );
  idleCallbacks.length = 0;
  // Observe the activation path before the independent idle prefetch is permitted to run.
  vi.stubGlobal('requestIdleCallback', (callback: IdleRequestCallback) =>
    idleCallbacks.push(callback),
  );
  vi.stubGlobal('cancelIdleCallback', () => undefined);
});
afterEach(() => {
  stopAllApps();
  worker.resetHandlers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});
afterAll(() => vi.unstubAllEnvs());

async function activate() {
  await userEvent.click(await screen.findByRole('button', { name: /^Comment/ }));
  const box = await screen.findByRole('textbox', { name: 'Comment' });
  await waitFor(() => {
    expect(box).toHaveAttribute('contenteditable', 'true');
    expect(box).toHaveFocus();
  });
  return box;
}
async function sendingEditor(original: HTMLElement) {
  return waitFor(() => {
    const current = screen.getByLabelText('Comment', { selector: '[contenteditable]' });
    expect(current).not.toBe(original);
    expect(current).toHaveAttribute('contenteditable', 'false');
    return current;
  });
}
async function typeLinkedMention() {
  const box = await activate();
  await userEvent.keyboard('See [[[[smp');
  const option = await screen.findByRole('option', { name: /T-1/ });
  await userEvent.click(option);
  expect(box.querySelector('[data-type="entity-ref"]')).not.toBeNull();
  await userEvent.keyboard(' thanks @maya');
  return box;
}
async function postImmediately(text: string, method: string) {
  // Hold the debounce even on a busy runner; submission must flush the actual editor document.
  // Keep other timers real: replacing the clock can discard React Query's queued notifications.
  const timers: Window = window;
  const schedule = timers.setTimeout.bind(timers);
  const held: number[] = [];
  const timer = vi
    .spyOn(timers, 'setTimeout')
    .mockImplementation((handler: TimerHandler, delay?: number, ...args: unknown[]) => {
      const id = schedule(handler, delay === 150 ? 2_147_483_647 : delay, ...args);
      if (delay === 150) held.push(id);
      return id;
    });
  try {
    await userEvent.keyboard(text);
    if (method === 'Mod-Enter') await userEvent.keyboard(`{${mod}>}{Enter}{/${mod}}`);
    else await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
  } finally {
    timer.mockRestore();
    for (const id of held) window.clearTimeout(id);
  }
}
function postedArticle(text: string) {
  const posted = required(
    [...(mockComments.items.get('T-1')?.values() ?? [])].find(
      (comment) => comment.body_md === `${text}\n`,
    ),
  );
  return required(document.querySelector<HTMLElement>(`[data-comment-id="${posted.id}"]`));
}

describe('rich comment composer with MSW and the real editor (G6)', () => {
  it('requests no editor implementation while reading, then Tab mounts and focuses the editor', async () => {
    const readingStarted = performance.now();
    const requests: PerformanceEntry[] = [];
    const collect = (entries: PerformanceEntry[]) => {
      requests.push(
        ...entries.filter(
          (entry) =>
            entry.startTime >= readingStarted &&
            /RichTextEditorImpl|\/react\/instance\.ts|\/schema\/extensions\.ts/.test(entry.name),
        ),
      );
    };
    // The page's resource timeline includes test imports and can already have filled its buffer.
    // Observe this app boot independently, including reads that finish after activation.
    const observer = new PerformanceObserver((list) => {
      collect(list.getEntries());
    });
    observer.observe({ type: 'resource' });
    const editorRequestsBefore = (until = Infinity) => {
      collect(observer.takeRecords());
      return requests.filter((entry) => entry.startTime < until).map((entry) => entry.name);
    };
    try {
      await startApp('/tasks/T-1');
      const activation = await screen.findByRole('button', { name: /^Comment/ });
      expect(document.querySelector('[contenteditable]')).toBeNull();
      await waitFor(() => {
        expect(idleCallbacks.length).toBeGreaterThan(0);
      });
      expect(editorRequestsBefore()).toEqual([]);
      // Put a keyboard stop immediately before the activation button, then use a real Tab.
      const before = document.createElement('button');
      activation.before(before);
      before.focus();
      const activatedAt = performance.now();
      await userEvent.keyboard('{Tab}');
      before.remove();
      const box = await screen.findByRole('textbox', { name: 'Comment' });
      await waitFor(() => {
        expect(box).toHaveAttribute('contenteditable', 'true');
        expect(box).toHaveFocus();
      });
      // Prove the observer sees the activation load even when the page's timing buffer is full.
      await waitFor(() => {
        expect(editorRequestsBefore()).not.toEqual([]);
      });
      expect(editorRequestsBefore(activatedAt)).toEqual([]);
      await userEvent.keyboard('Typed after Tab');
      expect(box).toHaveTextContent('Typed after Tab');
    } finally {
      observer.disconnect();
    }
  });

  it.each(['Mod-Enter', 'Submit button'])(
    'clears the editor after immediate %s submission and posts the next comment without the first text',
    async (method) => {
      await startApp('/tasks/T-1');
      await activate();
      await postImmediately('First quick comment', method);
      await waitFor(() => {
        expect(writes()[0]?.body).toMatchObject({ body_md: 'First quick comment\n' });
        expect(postedArticle('First quick comment')).toHaveTextContent('First quick comment');
        expect(screen.queryByText('Sending…')).toBeNull();
      });
      const box = await waitFor(() => {
        const current = screen.getByLabelText('Comment', { selector: '[contenteditable]' });
        expect(current).toHaveAttribute('contenteditable', 'true');
        expect(current).toHaveTextContent(/^$/);
        expect(current).toHaveFocus();
        return current;
      });
      expect(box.querySelector('.is-empty')).toHaveAttribute(
        'data-placeholder',
        'Leave a comment…',
      );
      expect(localStorage.getItem(COMMENT_DRAFTS_KEY)).toBeNull();

      await postImmediately('Second quick comment', method);
      await waitFor(() => {
        expect(writes()).toHaveLength(2);
        expect(writes()[1]?.body).toMatchObject({ body_md: 'Second quick comment\n' });
        const article = postedArticle('Second quick comment');
        expect(article).toHaveTextContent('Second quick comment');
        expect(article).not.toHaveTextContent('First quick comment');
        expect(screen.queryByText('Sending…')).toBeNull();
      });
      expect(localStorage.getItem(COMMENT_DRAFTS_KEY)).toBeNull();
    },
  );

  it('restores a failed immediate post in the editor and saves the next unsent draft after retry', async () => {
    const app = await startApp('/tasks/T-1');
    await activate();
    mockComments.failNext = 422;
    await postImmediately('Keep this failed comment', 'Mod-Enter');
    await screen.findByText('Could not post comment', { selector: '[role="alert"]' });
    await waitFor(() => {
      const restored = screen.getByLabelText('Comment', { selector: '[contenteditable]' });
      expect(restored).toHaveTextContent('Keep this failed comment');
      expect(restored).toHaveAttribute('contenteditable', 'true');
      expect(restored).toHaveFocus();
    });
    await userEvent.keyboard(`{${mod}>}{Enter}{/${mod}}`);
    await waitFor(() => {
      expect(postedArticle('Keep this failed comment')).toBeVisible();
      expect(screen.queryByText('Sending…')).toBeNull();
    });
    await waitFor(() => {
      const next = screen.getByLabelText('Comment', { selector: '[contenteditable]' });
      expect(next).toHaveTextContent(/^$/);
      expect(next).toHaveAttribute('contenteditable', 'true');
      expect(next).toHaveFocus();
    });
    await userEvent.keyboard('A new unsent draft');
    app.unmount();
    expect(localStorage.getItem(COMMENT_DRAFTS_KEY)).toContain('A new unsent draft');
    expect(localStorage.getItem(COMMENT_DRAFTS_KEY)).not.toContain('Keep this failed comment');
  });

  it.each(['success', 'failure'] as const)(
    'returns focus to the editable current editor after a held %s',
    async (outcome) => {
      await startApp('/tasks/T-1');
      const original = await activate();
      let settle: () => void = () => undefined;
      const pending = new Promise<void>((resolve) => {
        settle = resolve;
      });
      worker.use(
        http.post('/api/v1/comments', async () => {
          await pending;
        }),
      );
      if (outcome === 'failure') mockComments.failNext = 422;
      try {
        await postImmediately('A held comment', 'Mod-Enter');
        const current = await sendingEditor(original);
        settle();
        await waitFor(() => {
          expect(current).toHaveAttribute('contenteditable', 'true');
          expect(current).toHaveTextContent(outcome === 'failure' ? 'A held comment' : /^$/);
          expect(current).toHaveFocus();
          expect(screen.queryByText('Sending…')).toBeNull();
        });
      } finally {
        settle();
      }
    },
  );

  it.each(['success', 'failure'] as const)(
    'preserves focus moved outside the composer while a held %s settles',
    async (outcome) => {
      await startApp('/tasks/T-1');
      const original = await activate();
      let settle: () => void = () => undefined;
      const pending = new Promise<void>((resolve) => {
        settle = resolve;
      });
      worker.use(
        http.post('/api/v1/comments', async () => {
          await pending;
        }),
      );
      if (outcome === 'failure') mockComments.failNext = 422;
      const elsewhere = document.createElement('button');
      elsewhere.textContent = 'Another control';
      document.body.append(elsewhere);
      try {
        await postImmediately('A held comment', 'Mod-Enter');
        const current = await sendingEditor(original);
        await userEvent.click(elsewhere);
        expect(elsewhere).toHaveFocus();
        settle();
        await waitFor(() => {
          expect(current).toHaveAttribute('contenteditable', 'true');
          expect(current).toHaveTextContent(outcome === 'failure' ? 'A held comment' : /^$/);
          expect(screen.queryByText('Sending…')).toBeNull();
        });
        // The editor's own autofocus command runs on the next animation frame.
        await new Promise<void>((resolve) => {
          requestAnimationFrame(() => {
            resolve();
          });
        });
        expect(elsewhere).toHaveFocus();
      } finally {
        settle();
        elsewhere.remove();
      }
    },
  );

  it.each(['Mod-Enter', 'Submit button'])(
    'sends a picked [[T-1]] and a trailing typed @maya through %s and raises Maya’s Inbox item',
    async (method) => {
      await startApp('/tasks/T-1');
      const inboxBefore = new Set(mockInbox.items.get(maya)?.keys());
      await typeLinkedMention();
      if (method === 'Mod-Enter') await userEvent.keyboard(`{${mod}>}{Enter}{/${mod}}`);
      else await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
      await waitFor(() => {
        expect(writes()).toHaveLength(1);
      });
      await waitFor(() => {
        expect(writes()[0]?.body).toMatchObject({ body_md: 'See [[T-1]] thanks @maya\n' });
      });
      await waitFor(() => {
        expect(
          [...(mockInbox.items.get(maya)?.values() ?? [])].filter(
            (item) => !inboxBefore.has(item.id),
          ),
        ).toEqual([
          expect.objectContaining({
            type_id: 'comments.mention',
            state: 'open',
            actor_user_id: tom,
            subject_ref: 'T-1',
          }),
        ]);
      });
      await waitFor(() => {
        expect(screen.queryByText('Sending…')).toBeNull();
      });
      const posted = [...(mockComments.items.get('T-1')?.values() ?? [])].find(
        (comment) => comment.body_md === 'See [[T-1]] thanks @maya\n',
      );
      const article = document.querySelector(`[data-comment-id="${posted?.id ?? ''}"]`);
      expect(article).not.toBeNull();
      expect(within(required(article as HTMLElement | null)).getByText('@Maya Lind')).toBeVisible();
      await waitFor(() =>
        expect(screen.getByRole('textbox', { name: 'Comment' })).toHaveTextContent(/^$/),
      );
      expect(localStorage.getItem(COMMENT_DRAFTS_KEY)).toBeNull();
    },
  );

  it('Escape cancels a typed reply after the shared @ picker has closed', async () => {
    await startApp('/tasks/T-1');
    await screen.findAllByRole('button', { name: 'Reply' });
    await waitFor(() => {
      expect(screen.queryAllByText('Loading name')).toHaveLength(0);
    });
    await userEvent.click(screen.getAllByRole('button', { name: 'Reply' })[0] as HTMLElement);
    const box = await screen.findByRole('textbox', { name: 'Reply' });
    await waitFor(() => expect(box).toHaveFocus());
    await userEvent.keyboard('A reply to cancel');
    await userEvent.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('textbox', { name: 'Reply' })).toBeNull();
    });
    await userEvent.click(screen.getAllByRole('button', { name: 'Reply' })[0] as HTMLElement);
    const withPicker = await screen.findByRole('textbox', { name: 'Reply' });
    await waitFor(() => expect(withPicker).toHaveFocus());
    await userEvent.keyboard('Thanks @ma');
    await screen.findByRole('option', { name: /Maya Lind/ });
    await userEvent.keyboard('{Escape}');
    expect(withPicker).toHaveFocus();
    expect(withPicker).toHaveTextContent('Thanks @ma');
    expect(screen.queryByRole('listbox', { name: 'People' })).toBeNull();
    await userEvent.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('textbox', { name: 'Reply' })).toBeNull();
    });
    expect(writes()).toHaveLength(0);
  });

  it('restores a canonical draft after reloading the app in the same browser session', async () => {
    const app = await startApp('/tasks/T-1');
    await typeLinkedMention();
    await userEvent.click(screen.getByRole('heading', { name: 'Activity' }));
    await waitFor(() => {
      expect(localStorage.getItem(COMMENT_DRAFTS_KEY)).toContain('[[T-1]]');
    });
    app.unmount();
    await startApp('/tasks/T-1');
    const activation = await screen.findByRole('button', { name: /^Comment/ });
    expect(activation).toHaveTextContent('See [[T-1]] thanks @maya');
    const restored = await activate();
    expect(restored.querySelector('[data-type="mention"][data-handle="maya"]')).not.toBeNull();
    await userEvent.keyboard(`{${mod}>}{Enter}{/${mod}}`);
    await waitFor(() => {
      expect(writes()[0]?.body).toMatchObject({ body_md: 'See [[T-1]] thanks @maya\n' });
    });
  });

  it('opening an old literal \\@maya, blurring and submitting unchanged makes no write', async () => {
    const comments = required(mockComments.items.get('T-1'));
    const old = required([...comments.values()][0]);
    comments.set(old.id, { ...old, author_user_id: tom, body_md: 'A literal \\@maya' });
    await startApp('/tasks/T-1');
    const body = await screen.findByText('A literal @maya');
    await waitFor(() => {
      expect(screen.queryAllByText('Loading name')).toHaveLength(0);
    });
    await userEvent.click(
      within(required(body.closest('article'))).getByRole('button', { name: 'Edit' }),
    );
    const box = await screen.findByLabelText('Edit comment', { selector: '[contenteditable]' });
    await waitFor(() => expect(box).toHaveFocus());
    await userEvent.click(screen.getByRole('heading', { name: 'Activity' }));
    expect(box.querySelector('[data-type="mention"]')).toBeNull();
    expect(
      within(required(box.closest('form'))).getByRole('button', { name: 'Submit' }),
    ).toBeDisabled();
    // The text ends in `@maya`, so the list of people opens and the box becomes a combobox. The
    // click looks the box up by its role: wait for the change, or it can miss the box.
    await waitFor(() => expect(box).toHaveAttribute('role', 'combobox'));
    await userEvent.click(box);
    await userEvent.keyboard(`{${mod}>}{Enter}{/${mod}}`);
    expect(writes()).toHaveLength(0);
    expect(comments.get(old.id)?.body_md).toBe('A literal \\@maya');
    expect(extractHandles(required(comments.get(old.id)).body_md)).toEqual([]);
  });
});

function required<T>(value: T | null | undefined): T {
  if (value == null) throw new Error('Missing composer fixture');
  return value;
}
