import {
  commentReads,
  commentUser,
  commentWrites,
  commentsServer,
  mountComments,
  setupCommentTests,
} from './test-helpers';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { onlineManager } from '@tanstack/react-query';
import { delay, http, HttpResponse } from 'msw';
import { describe, expect, it, vi } from 'vitest';
import axe from 'axe-core';
import { mockComments, seedMockComments } from '@/mocks/comments';
import { takeNotifications } from '@/data/notify';
import { clearClientState } from '@/data/session';
import { COMMENT_DRAFTS_KEY } from '@/shell/prefs';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { ActivityStream } from './ActivityStream';
import { createCommentDrafts } from './drafts';
import { invalidateComments } from './api';

// The 2,200-comment fixtures load eleven pages through the scheduler; on a loaded runner that
// exceeds Vitest's default 5 s per test (the assertions keep their own, shorter waits).
vi.setConfig({ testTimeout: 20_000 });
setupCommentTests();
const stream = () => screen.getByRole('region', { name: 'Comments' });
const item = (body: string) =>
  screen.getByText(body, { exact: false }).closest('article') as HTMLElement;
const start = (options: Parameters<typeof mountComments>[1] = {}) =>
  mountComments(<ActivityStream subject="T-1" />, options);
const loaded = async () => {
  await screen.findByText('I checked the task links.');
  await userEvent.click(screen.getByRole('button', { name: /^Comment/ }));
  await screen.findByRole('textbox', { name: 'Comment' });
};
const type = (input: HTMLElement, text: string) =>
  fireEvent.input(input, {
    target: { value: text, selectionStart: text.length, selectionEnd: text.length },
  });

describe('entity comments @SHL-FR-30 @SHL-FR-32 @SHL-FR-26', () => {
  it('@SHL-FR-32 cancels a composer draft save when client state is cleared before the debounce fires', async () => {
    await start();
    await loaded();
    vi.useFakeTimers();
    try {
      type(screen.getByRole('textbox', { name: 'Comment' }), 'Private draft before sign-out');
      await act(() => clearClientState());
      await act(() => vi.advanceTimersByTimeAsync(300));
      expect(localStorage.getItem(COMMENT_DRAFTS_KEY)).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it('renders one-level replies, author names, agent attribution, times and named mention chips @SHL-FR-31', async () => {
    const requests: string[] = [];
    commentsServer.events.on('request:start', ({ request }) =>
      requests.push(new URL(request.url).pathname),
    );
    await start();
    await loaded();
    expect(screen.getByRole('heading', { level: 2, name: 'Comments' })).toHaveAttribute(
      'id',
      'comments',
    );
    expect(item('Looks good,')).toHaveAttribute('data-root-id');
    expect(screen.getByRole('img', { name: 'Agent' })).toHaveAttribute('data-agent', 'fallback');
    expect(stream()).toHaveTextContent(`Agent for ${commentUser.display_name}`);
    expect(await within(stream()).findByText('Tom Becker')).toBeVisible();
    expect(stream().querySelector('time[title]')).not.toBeNull();
    expect(screen.getByRole('link', { name: 'T-2' })).toHaveAttribute('href', '/r/T-2');
    expect(screen.getByText('@Maya Lind').closest('a,button')).toBeNull();
    expect(requests).toEqual(['/api/v1/comments', '/api/v1/users:batchGet']);
  });

  it.each(['metaKey', 'ctrlKey'])(
    'creates with %s+Enter, retries with the same Idempotency-Key, clears only its draft and never writes a mutation response into the cache',
    async (modifier) => {
      const app = await start();
      await loaded();
      const setData = vi.spyOn(app.queryClient, 'setQueryData');
      mockComments.failNext = 503;
      const box = screen.getByRole('textbox', { name: 'Comment' });
      type(box, 'A new comment');
      fireEvent.keyDown(box, { key: 'Enter', [modifier]: true });
      await screen.findByText('A new comment');
      await waitFor(() => {
        expect(screen.queryByText('Sending…')).toBeNull();
      });
      expect(commentWrites()).toHaveLength(2);
      expect(commentWrites()[0]?.idempotencyKey).toMatch(/^[0-9A-HJKMNP-TV-Z]{26}$/);
      expect(commentWrites()[1]?.idempotencyKey).toBe(commentWrites()[0]?.idempotencyKey);
      expect(setData).not.toHaveBeenCalled();
      setData.mockRestore();
      expect(createCommentDrafts(app.services.user).read('new:T-1')).toBe('');
    },
  );

  it('keeps Sending… until a refetch contains its id, restores text on error and raises a toast', async () => {
    await start();
    await loaded();
    mockComments.delayMs = (q) => (q.has('subject') ? 250 : 30);
    const box = screen.getByRole('textbox', { name: 'Comment' });
    type(box, 'Held until read');
    fireEvent.keyDown(box, { key: 'Enter', ctrlKey: true });
    expect(await screen.findByText('Sending…')).toBeInTheDocument();
    await waitFor(() => {
      expect(commentWrites()[0]?.endedAt).toBeDefined();
    });
    expect(screen.getByText('Sending…')).toBeInTheDocument();
    await waitFor(() => {
      expect(screen.queryByText('Sending…')).toBeNull();
    });
    mockComments.delayMs = 0;
    mockComments.failNext = 422;
    const next = screen.getByRole('textbox', { name: 'Comment' });
    type(next, 'Please keep me');
    fireEvent.keyDown(next, { key: 'Enter', ctrlKey: true });
    await waitFor(() =>
      expect(screen.getByRole('textbox', { name: 'Comment' })).toHaveValue('Please keep me'),
    );
    expect(screen.queryByText('Sending…')).toBeNull();
    expect(takeNotifications().some((n) => n.title === 'Could not post comment')).toBe(true);
  });

  it('drops a pending create immediately on an authorization generation change and ignores its late success', async () => {
    const app = await start();
    await loaded();
    mockComments.delayMs = 250;
    const box = screen.getByRole('textbox', { name: 'Comment' });
    type(box, 'Late private text');
    fireEvent.keyDown(box, { key: 'Enter', metaKey: true });
    await screen.findByText('Sending…');
    act(() => {
      app.layer.generation.advance();
    });
    await waitFor(() => {
      expect(screen.queryByText('Sending…')).toBeNull();
    });
    await waitFor(() => {
      expect(commentWrites()[0]?.endedAt).toBeDefined();
    });
    expect(screen.queryByText('Late private text')).toBeNull();
    expect(screen.getByRole('textbox', { name: 'Comment' })).toHaveValue('');
  });

  it('edits with If-Match, keeps unrelated new and reply drafts, and cancels with Escape', async () => {
    const app = await start();
    await loaded();
    const drafts = createCommentDrafts(app.services.user);
    const root = [...(mockComments.items.get('T-1')?.values() ?? [])][0];
    if (!root) throw new Error('fixture');
    drafts.write('new:T-1', 'unsent root');
    drafts.write(`reply:T-1:${root.id}`, 'unsent reply');
    const article = item('I checked the task links.');
    await userEvent.click(within(article).getByRole('button', { name: 'Edit' }));
    let box = screen.getByRole('textbox', { name: 'Edit comment' });
    type(box, 'Cancelled edit');
    fireEvent.keyDown(box, { key: 'Escape' });
    expect(screen.queryByRole('textbox', { name: 'Edit comment' })).toBeNull();
    await userEvent.click(within(article).getByRole('button', { name: 'Edit' }));
    box = screen.getByRole('textbox', { name: 'Edit comment' });
    type(box, 'Saved edit');
    fireEvent.keyDown(box, { key: 'Enter', ctrlKey: true });
    await screen.findByText('Saved edit');
    expect(commentWrites()[0]).toMatchObject({
      method: 'PATCH',
      ifMatch: '"1"',
      body: { body_md: 'Saved edit' },
    });
    expect(await screen.findByText('edited')).toBeInTheDocument();
    expect(drafts.read('new:T-1')).toBe('unsent root');
    expect(drafts.read(`reply:T-1:${root.id}`)).toBe('unsent reply');
  });

  it('keeps an edit on 412 and refetches with the reload explanation', async () => {
    await start();
    await loaded();
    await userEvent.click(
      within(item('I checked the task links.')).getByRole('button', { name: 'Edit' }),
    );
    mockComments.failNext = 412;
    const box = screen.getByRole('textbox', { name: 'Edit comment' });
    type(box, 'My edit');
    fireEvent.keyDown(box, { key: 'Enter', ctrlKey: true });
    expect(await screen.findByText('This comment changed. Reload it.')).toBeInTheDocument();
    expect(box).toHaveValue('My edit');
    await waitFor(() => {
      expect(commentReads().length).toBeGreaterThan(1);
    });
  });

  it('@SHL-FR-32 keeps the editor base version across refetches and conflict retries until reopened', async () => {
    await start();
    await loaded();
    const article = item('I checked the task links.');
    const id = article.dataset.commentId;
    const comments = mockComments.items.get('T-1');
    const original = id ? comments?.get(id) : undefined;
    if (!original || !comments) throw new Error('fixture');
    await userEvent.click(within(article).getByRole('button', { name: 'Edit' }));
    const box = screen.getByRole('textbox', { name: 'Edit comment' });
    type(box, 'My pending edit');
    comments.set(original.id, {
      ...original,
      body_md: 'Saved in another tab',
      version: 2,
      edited_at: '2026-10-24T10:00:00Z',
    });
    await act(() => invalidateComments('T-1'));
    expect(await within(article).findByText('edited')).toBeInTheDocument();
    const responses: number[] = [];
    commentsServer.events.on('response:mocked', ({ request, response }) => {
      if (request.method === 'PATCH') responses.push(response.status);
    });
    fireEvent.keyDown(box, { key: 'Enter', ctrlKey: true });
    await waitFor(() => {
      expect(responses).toHaveLength(1);
    });
    expect({ ifMatch: commentWrites()[0]?.ifMatch, status: responses[0] }).toEqual({
      ifMatch: '"1"',
      status: 412,
    });
    expect(await screen.findByText('This comment changed. Reload it.')).toBeInTheDocument();
    expect(box).toHaveValue('My pending edit');
    expect(comments.get(original.id)).toMatchObject({
      body_md: 'Saved in another tab',
      version: 2,
    });
    await waitFor(() => expect(box).toBeEnabled());
    fireEvent.keyDown(box, { key: 'Enter', ctrlKey: true });
    await waitFor(() => {
      expect(responses).toHaveLength(2);
    });
    expect(commentWrites()[1]?.ifMatch).toBe('"1"');
    expect(responses[1]).toBe(412);
    expect(box).toHaveValue('My pending edit');
    await waitFor(() => expect(box).toBeEnabled());
    await userEvent.click(within(article).getByRole('button', { name: 'Cancel' }));
    await userEvent.click(within(article).getByRole('button', { name: 'Edit' }));
    const reopened = screen.getByRole('textbox', { name: 'Edit comment' });
    expect(reopened).toHaveValue('Saved in another tab');
    type(reopened, 'Explicitly reopened edit');
    fireEvent.keyDown(reopened, { key: 'Enter', ctrlKey: true });
    await screen.findByText('Explicitly reopened edit');
    expect(commentWrites()[2]?.ifMatch).toBe('"2"');
    expect(responses[2]).toBe(200);
  });

  it('confirms delete, sends If-Match and keeps the deleted root’s replies', async () => {
    await start();
    await loaded();
    const root = item('Let’s use');
    await userEvent.click(within(root).getByRole('button', { name: 'Delete' }));
    const dialog = await screen.findByRole('dialog', { name: 'Delete comment?' });
    expect(commentWrites()).toHaveLength(0);
    await userEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    expect(commentWrites()).toHaveLength(0);
    await userEvent.click(within(root).getByRole('button', { name: 'Delete' }));
    await userEvent.click(
      within(await screen.findByRole('dialog')).getByRole('button', { name: 'Delete comment' }),
    );
    await screen.findByText('Comment deleted');
    expect(screen.getByText('@Maya Lind')).toBeInTheDocument();
    expect(commentWrites()[0]).toMatchObject({ method: 'DELETE', ifMatch: '"1"' });
  });

  it.each(['member', 'admin'] as const)(
    'offers Edit only on own comments and Delete also to admins (%s)',
    async (role) => {
      await start({ role });
      await loaded();
      const other = item('Looks good,');
      expect(within(other).queryByRole('button', { name: 'Edit' })).toBeNull();
      expect(within(other).queryByRole('button', { name: 'Delete' }) !== null).toBe(
        role === 'admin',
      );
      expect(within(other).queryByRole('button', { name: 'Reply' })).toBeNull();
    },
  );

  it('posts replies under the root and restores isolated drafts on mount with a 300 ms debounce', async () => {
    const drafts = createCommentDrafts({ id: commentUser.id, role: 'member' });
    drafts.write('new:T-1', 'Root draft');
    await start();
    await loaded();
    expect(screen.getByRole('textbox', { name: 'Comment' })).toHaveValue('Root draft');
    await userEvent.click(within(item('Let’s use')).getByRole('button', { name: 'Reply' }));
    const reply = screen.getByRole('textbox', { name: 'Reply' });
    type(reply, 'Reply draft');
    const root = [...(mockComments.items.get('T-1')?.values() ?? [])][0];
    if (!root) throw new Error('fixture');
    expect(drafts.read(`reply:T-1:${root.id}`)).toBe('');
    await waitFor(() => {
      expect(drafts.read(`reply:T-1:${root.id}`)).toBe('Reply draft');
    });
    fireEvent.keyDown(reply, { key: 'Enter', ctrlKey: true });
    await screen.findByText('Reply draft');
    expect(commentWrites()[0]?.body).toMatchObject({ parent_id: root.id });
    expect(drafts.read(`reply:T-1:${root.id}`)).toBe('');
    expect(drafts.read('new:T-1')).toBe('Root draft');
  });

  it('never saves guest drafts', async () => {
    await start({ role: 'guest' });
    await loaded();
    type(screen.getByRole('textbox', { name: 'Comment' }), 'Guest draft');
    await new Promise((resolve) => setTimeout(resolve, 350));
    expect(localStorage.getItem(COMMENT_DRAFTS_KEY)).toBeNull();
  });

  it.each(['offline', 'maintenance'])(
    'blocks every write while %s and explains why',
    async (kind) => {
      await start();
      await loaded();
      const box = screen.getByRole('textbox', { name: 'Comment' });
      type(box, 'Blocked');
      act(() => {
        if (kind === 'offline') onlineManager.setOnline(false);
        else maintenanceStore.getState().setMaintenance({ read_only: true });
      });
      expect(
        await screen.findByText(kind === 'offline' ? 'Offline' : 'Read-only maintenance'),
      ).toBeInTheDocument();
      expect(screen.getByRole('button', { name: 'Submit' })).toBeDisabled();
      expect(box).toHaveAttribute('readonly');
      fireEvent.keyDown(box, { key: 'Enter', ctrlKey: true });
      expect(commentWrites()).toHaveLength(0);
    },
  );

  it('shows empty, loading and failed-refetch states with Retry replacing stale rows', async () => {
    seedMockComments('T-1', 0);
    mockComments.delayMs = 80;
    const app = await start();
    expect(await screen.findByText('Loading comments…')).toBeInTheDocument();
    await screen.findByText('No comments yet.');
    seedMockComments('T-1', 1);
    await act(() => invalidateComments('T-1'));
    await screen.findByText('Task comment 1');
    commentsServer.use(
      http.get('/api/v1/comments', async () => {
        await delay(10);
        return HttpResponse.json({}, { status: 403 });
      }),
    );
    await act(() =>
      app.layer.readEpochs.invalidate({ predicate: (q) => q.queryKey[2] === 'comments' }),
    );
    await screen.findByText('Could not load comments');
    expect(screen.queryByText('Task comment 1')).toBeNull();
    commentsServer.resetHandlers();
    await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await screen.findByText('Task comment 1');
  });

  it('says "1 comment", not "1 comments", for a single comment', async () => {
    seedMockComments('T-1', 1);
    await start();
    await screen.findByText('Task comment 1');
    expect(screen.getByText('1 comment')).toBeInTheDocument();
    expect(screen.queryByText('1 comments')).toBeNull();
  });

  it('loads all 2,200 comments but renders a measured window with an accessible total', async () => {
    seedMockComments('T-1', 2200);
    const rect = vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({
      x: 0,
      y: 0,
      top: 0,
      left: 0,
      bottom: 600,
      right: 800,
      height: 600,
      width: 800,
      toJSON: () => ({}),
    });
    const height = vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(600);
    const width = vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(800);
    const itemHeight = vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(120);
    const app = await start();
    await waitFor(
      () =>
        expect(screen.getByRole('list', { name: 'Comment threads' })).toHaveAttribute(
          'data-comment-count',
          '2200',
        ),
      { timeout: 10000 },
    );
    expect(commentReads()).toHaveLength(11);
    expect(within(stream()).getAllByRole('article').length).toBeLessThan(200);
    expect(within(stream()).getAllByRole('article').length).toBeGreaterThan(0);
    app.unmount();
    rect.mockRestore();
    height.mockRestore();
    width.mockRestore();
    itemHeight.mockRestore();
  });

  it('has no accessibility violations, with the rich composer activated', async () => {
    const { container } = await start();
    await loaded();
    const results = await axe.run(container, { rules: { 'color-contrast': { enabled: false } } });
    expect(results.violations).toEqual([]);
  });

  it('uses the page scroll container and shows a local create and a remote reply to the oldest root across 2,200 comments', async () => {
    const first = seedMockComments('T-1', 2200)[0];
    if (!first) throw new Error('fixture');
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(600);
    vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(800);
    vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(120);
    const app = await mountComments(
      <div data-page-scroll="" aria-label="Task page">
        <h2>Details</h2>
        <ActivityStream subject="T-1" />
      </div>,
      { realtime: true },
    );
    await waitFor(() => {
      expect(screen.getByRole('list', { name: 'Comment threads' })).toHaveAttribute(
        'data-comment-count',
        '2200',
      );
    });
    const page = screen.getByLabelText('Task page'),
      list = screen.getByRole('list', { name: 'Comment threads' });
    page.scrollTop = Number.parseFloat(list.style.height) - 600;
    fireEvent.scroll(page);
    expect(await screen.findByText('Task comment 2200')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: /^Comment/ }));
    const box = screen.getByRole('textbox', { name: 'Comment' });
    type(box, 'My newest comment');
    fireEvent.keyDown(box, { key: 'Enter', metaKey: true });
    await waitFor(() => {
      expect(commentWrites()).toHaveLength(1);
    });
    await waitFor(() => {
      expect(screen.queryByText('Sending…')).toBeNull();
    });
    expect(screen.getByText('My newest comment').closest('article')).toHaveAttribute(
      'data-comment-id',
    );
    const reply = {
      ...first,
      id: '0198f0c0-2000-7000-8000-999999999991',
      parent_id: first.id,
      body_md: 'Remote reply to the first root',
      author_user_id: '0198f0c0-0000-7000-8000-999999999992',
      created_at: '2026-10-25T12:00:00Z',
    };
    mockComments.items.get('T-1')?.set(reply.id, reply);
    act(() => {
      app.socket.emit({
        t: 'notify',
        sub: app.socket.subId('activity:T-1') ?? '',
        kind: 'comments.comment.created',
        ref: 'T-1',
        id: reply.id,
      });
    });
    await waitFor(() => {
      expect(list).toHaveAttribute('data-comment-count', '2202');
    });
    page.scrollTop = 0;
    fireEvent.scroll(page);
    expect((await screen.findByText(reply.body_md)).closest('article')).toHaveAttribute(
      'data-root-id',
      first.id,
    );
    app.unmount();
    vi.restoreAllMocks();
  });
});

describe('ActivityStream variants (UI5 D11)', () => {
  it('keeps the heading and the inactive composer by default', async () => {
    await mountComments(<ActivityStream subject="T-1" />);
    expect(await screen.findByRole('heading', { name: 'Comments' })).toBeVisible();
    expect(await screen.findByRole('button', { name: /^Comment/ })).toBeVisible();
  });

  it('omits the heading and shows the composer only when open in the page variant', async () => {
    const view = await mountComments(<ActivityStream subject="T-1" variant="page" />);
    await screen.findByText('I checked the task links.');
    expect(screen.queryByRole('heading', { name: 'Comments' })).toBeNull();
    expect(screen.queryByRole('button', { name: /^Comment/ })).toBeNull();
    view.unmount();
    await mountComments(
      <ActivityStream subject="T-1" variant="page" composerOpen initialDraft="> quoted" />,
    );
    expect(await screen.findByRole('textbox', { name: 'Comment' })).toHaveValue('> quoted');
  });

  it('page composer: no Cancel and no hint, and blur on an empty composer closes it', async () => {
    const onClose = vi.fn();
    await mountComments(
      <ActivityStream subject="T-1" variant="page" composerOpen onComposerClose={onClose} />,
    );
    const box = await screen.findByRole('textbox', { name: 'Comment' });
    expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull();
    expect(document.body.textContent).not.toContain('Use [[ to link');
    expect(await screen.findByRole('button', { name: 'Comment' })).toBeVisible();
    fireEvent.blur(box);
    await waitFor(() => {
      expect(onClose).toHaveBeenCalledTimes(1);
    });
  });

  it('page composer: blur with a draft keeps it open', async () => {
    const onClose = vi.fn();
    await mountComments(
      <ActivityStream
        subject="T-1"
        variant="page"
        composerOpen
        initialDraft="> quoted"
        onComposerClose={onClose}
      />,
    );
    fireEvent.blur(await screen.findByRole('textbox', { name: 'Comment' }));
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(onClose).not.toHaveBeenCalled();
  });

  it('panel variant keeps its heading, the hint placeholder and submit', async () => {
    await mountComments(<ActivityStream subject="T-1" />);
    expect(await screen.findByRole('heading', { name: 'Comments' })).toBeVisible();
    await screen.findByRole('button', { name: /^Comment/ });
    expect(document.body.textContent).toContain('Use [[ to link');
    expect(document.body.textContent).not.toContain('Add a comment…');
  });
});

describe('compact activity panel and header actions', () => {
  it('leaves the default panel unchanged: "Comments" heading, no header actions, text Submit', async () => {
    await mountComments(<ActivityStream subject="T-1" />);
    const heading = await screen.findByRole('heading', { level: 2, name: 'Comments' });
    expect(heading).toHaveAttribute('id', 'comments');
    expect(screen.queryByRole('heading', { name: 'Activity' })).toBeNull();
    await screen.findByRole('button', { name: /^Comment/ });
    expect(screen.queryByRole('button', { name: 'Attach file' })).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: /^Comment/ }));
    expect(await screen.findByRole('button', { name: 'Submit' })).toHaveTextContent('Submit');
  });

  it('renders headerActions right-aligned in the heading row', async () => {
    await mountComments(
      <ActivityStream subject="T-1" headerActions={<button type="button">Subscribe</button>} />,
    );
    const heading = await screen.findByRole('heading', { level: 2, name: 'Comments' });
    const action = screen.getByRole('button', { name: 'Subscribe' });
    // The heading and the actions share one row; the actions sit in their own right-hand group.
    expect(action.parentElement?.parentElement).toBe(heading.parentElement);
  });

  it('compact: a visible "Activity" heading, the "Leave a comment…" card and an icon send button', async () => {
    await mountComments(<ActivityStream subject="T-1" compact />);
    const heading = await screen.findByRole('heading', { level: 2, name: 'Activity' });
    expect(heading).toBeVisible();
    expect(heading).toHaveAttribute('id', 'comments');
    expect(screen.getByRole('region', { name: 'Activity' })).toBeInTheDocument();
    const preview = await screen.findByRole('button', { name: /^Comment/ });
    expect(preview).toHaveTextContent('Leave a comment…');
    await userEvent.click(preview);
    const box = await screen.findByRole('textbox', { name: 'Comment' });
    expect(box).toHaveAttribute('placeholder', 'Leave a comment…');
    const send = screen.getByRole('button', { name: 'Submit' });
    expect(send.textContent).toBe('');
    expect(send).toBeDisabled();
    type(box, 'A compact comment');
    await waitFor(() => {
      expect(send).toBeEnabled();
    });
    await userEvent.click(send);
    await waitFor(() => {
      expect(commentWrites()).toHaveLength(1);
    });
    expect(commentWrites()[0]?.body).toMatchObject({ body_md: 'A compact comment' });
  });

  it('compact: shows the attach button only when the host can take files, and hands the files over', async () => {
    const onAttach = vi.fn();
    const view = await mountComments(<ActivityStream subject="T-1" compact />);
    await screen.findByRole('button', { name: /^Comment/ });
    expect(screen.queryByRole('button', { name: 'Attach file' })).toBeNull();
    view.unmount();
    await mountComments(<ActivityStream subject="T-1" compact onAttach={onAttach} />);
    await screen.findByRole('button', { name: /^Comment/ });
    expect(screen.getByRole('button', { name: 'Attach file' })).toBeVisible();
    const file = new File(['x'], 'notes.txt', { type: 'text/plain' });
    await userEvent.upload(screen.getByLabelText('Choose files to attach'), file);
    expect(onAttach).toHaveBeenCalledWith([file]);
  });
});
