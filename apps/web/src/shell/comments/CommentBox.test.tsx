import {
  commentsServer,
  commentUser,
  commentWrites,
  editorProbe,
  mountComments,
  setupCommentTests,
} from './test-helpers';
import { act, createEvent, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it, vi } from 'vitest';
import { clearClientState } from '@/data/session';
import { mockComments } from '@/mocks/comments';
import { ActivityStream } from './ActivityStream';
import { CommentBox } from './CommentBox';
import { createCommentDrafts } from './drafts';

setupCommentTests();
const root = () => {
  const comment = [...(mockComments.items.get('T-1')?.values() ?? [])][0];
  if (!comment) throw new Error('Missing comment fixture');
  return { ...comment, author_via: null };
};
const activate = async () => {
  await userEvent.click(await screen.findByRole('button', { name: /^Comment/ }));
  return screen.findByRole('textbox', { name: 'Comment' });
};
const type = (box: HTMLElement, value: string) => fireEvent.input(box, { target: { value } });

describe('rich comment composer (G6, D18)', () => {
  it.each(['click', 'Tab', 'programmatic focus'])(
    'activates the focused editor through %s, with the stored draft at the caret',
    async (method) => {
      const drafts = createCommentDrafts({ id: commentUser.id, role: 'member' });
      drafts.write('new:T-1', 'First draft line\nSecond draft line');
      await mountComments(<CommentBox subject="T-1" rows={[]} />);
      const button = screen.getByRole('button', { name: /^Comment/ });
      expect(button).toHaveTextContent('First draft line');
      expect(screen.queryByRole('textbox')).toBeNull();
      if (method === 'click') await userEvent.click(button);
      else if (method === 'Tab') await userEvent.tab();
      else
        act(() => {
          button.focus();
        });
      const box = await screen.findByRole('textbox', { name: 'Comment' });
      expect(box).toHaveFocus();
      expect(box).toHaveValue('First draft line\nSecond draft line');
      await userEvent.keyboard(' more');
      expect(box).toHaveValue('First draft line\nSecond draft line more');
    },
  );

  it('reading a stream leaves the composer inactive until focus', async () => {
    await mountComments(<ActivityStream subject="T-1" />);
    await screen.findByText('I checked the task links.');
    expect(screen.getByRole('button', { name: /^Comment/ })).toHaveTextContent(
      'Write a comment… Use [[ to link, @ to mention',
    );
    expect(screen.queryByRole('textbox')).toBeNull();
    expect(document.querySelector('[contenteditable]')).toBeNull();
  });

  it.each(['Reply', 'Edit'] as const)('%s opens an editor already focused', async (action) => {
    await mountComments(<ActivityStream subject="T-1" />);
    const body = await screen.findByText('I checked the task links.');
    const article = body.closest('article');
    if (!article) throw new Error('Missing comment article');
    await userEvent.click(within(article).getByRole('button', { name: action }));
    expect(
      await screen.findByRole('textbox', { name: action === 'Edit' ? 'Edit comment' : 'Reply' }),
    ).toHaveFocus();
  });

  it.each(['button', 'Mod-Enter'])(
    'submits the latest text through %s before the debounce and React commit',
    async (method) => {
      await mountComments(<CommentBox subject="T-1" rows={[]} />);
      const box = await activate();
      box.focus();
      vi.useFakeTimers();
      try {
        act(() => {
          type(box, 'The latest text @maya');
          if (method === 'Mod-Enter') fireEvent.keyDown(box, { key: 'Enter', metaKey: true });
          else fireEvent.click(screen.getByRole('button', { name: 'Submit' }));
        });
        await act(() => vi.advanceTimersByTimeAsync(0));
      } finally {
        vi.useRealTimers();
      }
      await waitFor(() => {
        expect(commentWrites()).toHaveLength(1);
      });
      expect(commentWrites()[0]?.body).toMatchObject({ body_md: 'The latest text @maya' });
      expect(screen.getByRole('textbox', { name: 'Comment' })).toHaveValue('');
      expect(await screen.findByRole('article', { name: 'Sending comment' })).toHaveTextContent(
        'Sending…',
      );
    },
  );

  it('replaces the editor on access changes so resolved picker names cannot linger, preserving the latest draft', async () => {
    const app = await mountComments(<CommentBox subject="T-1" rows={[]} />);
    const box = await activate();
    type(box, 'Draft before an access change');
    act(() => {
      app.layer.generation.advance();
    });
    const replacement = await screen.findByRole('textbox', { name: 'Comment' });
    expect(replacement).not.toBe(box);
    expect(replacement).toHaveValue('Draft before an access change');
  });

  it('ignores retired editor flushes while posting and while composing the next draft', async () => {
    const app = await mountComments(<ActivityStream subject="T-1" />);
    const box = await activate();
    const retired = editorProbe.mock.calls.at(-1)?.[0];
    if (!retired) throw new Error('Missing editor callbacks');
    mockComments.delayMs = 250;
    type(box, 'The posted text');
    fireEvent.keyDown(box, { key: 'Enter', ctrlKey: true });
    await screen.findByText('Sending…');
    act(() => retired.onChange?.('The posted text'));
    expect(screen.getByRole('textbox', { name: 'Comment' })).toHaveValue('');
    const drafts = createCommentDrafts(app.services.user);
    expect(drafts.read('new:T-1')).toBe('');
    await waitFor(() => {
      expect(screen.queryByText('Sending…')).toBeNull();
    });
    const next = screen.getByRole('textbox', { name: 'Comment' });
    type(next, 'The next unsent draft');
    fireEvent.blur(next);
    act(() => retired.onChange?.('The posted text'));
    expect(next).toHaveValue('The next unsent draft');
    app.unmount();
    expect(drafts.read('new:T-1')).toBe('The next unsent draft');
  });

  it('does not send empty or whitespace-only Markdown', async () => {
    await mountComments(<CommentBox subject="T-1" rows={[]} />);
    const box = await activate();
    for (const value of ['', ' \n\t ']) {
      type(box, value);
      fireEvent.keyDown(box, { key: 'Enter', ctrlKey: true });
      fireEvent.submit(box.closest('form') as HTMLFormElement);
    }
    expect(commentWrites()).toHaveLength(0);
  });

  it('disables canonical unchanged edits and keeps the opened original across refetches', async () => {
    const comment = root();
    await mountComments(<CommentBox subject="T-1" comment={comment} rows={[]} />);
    const box = await screen.findByRole('textbox', { name: 'Edit comment' });
    const submit = screen.getByRole('button', { name: 'Submit' });
    expect(submit).toBeDisabled();
    // The editor serialises an otherwise unchanged legacy body with a terminal newline.
    type(box, `${comment.body_md}\n`);
    fireEvent.blur(box);
    await waitFor(() => expect(submit).toBeDisabled());
    fireEvent.keyDown(box, { key: 'Enter', ctrlKey: true });
    expect(commentWrites()).toHaveLength(0);
    type(box, 'A changed edit');
    fireEvent.blur(box);
    await waitFor(() => expect(submit).toBeEnabled());
    fireEvent.keyDown(box, { key: 'Enter', ctrlKey: true });
    await waitFor(() => {
      expect(commentWrites()).toHaveLength(1);
    });
    expect(commentWrites()[0]).toMatchObject({ method: 'PATCH', ifMatch: '"1"' });
  });

  it.each(['reply', 'edit'] as const)(
    'leaves a picker-handled Escape alone, then cancels the %s on the next Escape',
    async (kind) => {
      const onCancel = vi.fn();
      const comment = root();
      await mountComments(
        <CommentBox
          subject="T-1"
          {...(kind === 'reply' ? { parentId: comment.id } : { comment })}
          rows={[]}
          onCancel={onCancel}
        />,
      );
      const box = await screen.findByRole('textbox', {
        name: kind === 'reply' ? 'Reply' : 'Edit comment',
      });
      const handled = createEvent.keyDown(box, { key: 'Escape', bubbles: true, cancelable: true });
      handled.preventDefault();
      fireEvent(box, handled);
      expect(onCancel).not.toHaveBeenCalled();
      fireEvent.keyDown(box, { key: 'Escape' });
      expect(onCancel).toHaveBeenCalledOnce();
    },
  );

  it.each(['reply', 'edit'] as const)('does not cancel a pending %s mutation', async (kind) => {
    let complete: () => void = () => undefined;
    const pending = new Promise<void>((resolve) => {
      complete = resolve;
    });
    const comment = root();
    commentsServer.use(
      http.all('/api/v1/comments*', async ({ request }) => {
        if (request.method === 'GET') return;
        await pending;
        return HttpResponse.json(comment);
      }),
    );
    const onCancel = vi.fn();
    await mountComments(
      <CommentBox
        subject="T-1"
        {...(kind === 'reply' ? { parentId: comment.id } : { comment })}
        rows={[]}
        onCancel={onCancel}
      />,
    );
    const box = await screen.findByRole('textbox', {
      name: kind === 'reply' ? 'Reply' : 'Edit comment',
    });
    type(box, 'A pending change');
    fireEvent.blur(box);
    await waitFor(() => expect(screen.getByRole('button', { name: 'Submit' })).toBeEnabled());
    fireEvent.keyDown(box, { key: 'Enter', ctrlKey: true });
    try {
      await waitFor(() => expect(screen.getByRole('button', { name: 'Cancel' })).toBeDisabled());
      fireEvent.keyDown(box, { key: 'Escape' });
      expect(onCancel).not.toHaveBeenCalled();
    } finally {
      complete();
    }
  });

  it.each(['new', 'reply', 'edit'] as const)(
    'restores the %s draft after remount',
    async (kind) => {
      const comment = root();
      const props = {
        subject: 'T-1',
        rows: [],
        ...(kind === 'reply' ? { parentId: comment.id } : {}),
        ...(kind === 'edit' ? { comment } : {}),
      };
      const key =
        kind === 'new'
          ? 'new:T-1'
          : kind === 'reply'
            ? `reply:T-1:${comment.id}`
            : `edit:${comment.id}`;
      const label = kind === 'new' ? 'Comment' : kind === 'reply' ? 'Reply' : 'Edit comment';
      const app = await mountComments(<CommentBox {...props} />);
      const box =
        kind === 'new' ? await activate() : await screen.findByRole('textbox', { name: label });
      type(box, `Saved ${kind} draft`);
      fireEvent.blur(box);
      const drafts = createCommentDrafts(app.services.user);
      await waitFor(() => {
        expect(drafts.read(key)).toBe(`Saved ${kind} draft`);
      });
      app.unmount();
      await mountComments(<CommentBox {...props} />);
      const restored =
        kind === 'new' ? await activate() : await screen.findByRole('textbox', { name: label });
      expect(restored).toHaveValue(`Saved ${kind} draft`);
    },
  );

  it('flushes an editor draft on immediate unmount and cannot restore it after sign-out', async () => {
    const app = await mountComments(<CommentBox subject="T-1" rows={[]} />);
    const box = await activate();
    type(box, 'Draft before navigation');
    app.unmount();
    const drafts = createCommentDrafts(app.services.user);
    expect(drafts.read('new:T-1')).toBe('Draft before navigation');
    await clearClientState();
    expect(drafts.read('new:T-1')).toBe('');
  });

  it('drops the draft of a comment that was saved after the composer unmounted', async () => {
    mockComments.delayMs = 250;
    const app = await mountComments(<CommentBox subject="T-1" rows={[]} />);
    const box = await activate();
    type(box, 'Posted while leaving');
    await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
    await waitFor(() => {
      expect(commentWrites()).toHaveLength(1);
    });
    app.unmount();
    const drafts = createCommentDrafts(app.services.user);
    await waitFor(() => {
      expect(drafts.read('new:T-1')).toBe('');
    });
  });

  it('keeps a newer draft written under the same key while an earlier comment was in flight', async () => {
    mockComments.delayMs = 250;
    const app = await mountComments(<CommentBox subject="T-1" rows={[]} />);
    const box = await activate();
    type(box, 'Posted while leaving');
    await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
    await waitFor(() => {
      expect(commentWrites()).toHaveLength(1);
    });
    app.unmount();
    const drafts = createCommentDrafts(app.services.user);
    drafts.write('new:T-1', 'Reopened and typed again');
    await new Promise((resolve) => setTimeout(resolve, 500));
    expect(drafts.read('new:T-1')).toBe('Reopened and typed again');
  });

  it('does not recreate a saved edit draft on the final editor flush and reopens the current server body (M2)', async () => {
    const app = await mountComments(<ActivityStream subject="T-1" />);
    const comment = root();
    await screen.findByText('I checked the task links.');
    const article = document.querySelector<HTMLElement>(`[data-comment-id="${comment.id}"]`);
    if (!article) throw new Error('Missing comment article');
    await userEvent.click(within(article).getByRole('button', { name: 'Edit' }));
    const box = await screen.findByRole('textbox', { name: 'Edit comment' });
    type(box, 'My saved edit');
    fireEvent.blur(box);
    const form = box.closest('form');
    if (!form) throw new Error('Missing comment form');
    const submit = within(form).getByRole('button', { name: 'Submit' });
    await waitFor(() => expect(submit).toBeEnabled());
    await userEvent.click(submit);
    await waitFor(() => {
      expect(screen.queryByRole('textbox', { name: 'Edit comment' })).toBeNull();
    });
    const drafts = createCommentDrafts(app.services.user);
    expect(drafts.read(`edit:${comment.id}`)).toBe('');

    const comments = mockComments.items.get('T-1');
    const saved = comments?.get(comment.id);
    if (!comments || !saved) throw new Error('Missing saved comment');
    comments.set(comment.id, {
      ...saved,
      body_md: 'A newer server edit',
      version: saved.version + 1,
    });
    app.unmount();
    await mountComments(<ActivityStream subject="T-1" />);
    const current = (await screen.findByText('A newer server edit')).closest('article');
    if (!current) throw new Error('Missing updated comment article');
    await userEvent.click(within(current).getByRole('button', { name: 'Edit' }));
    expect(await screen.findByRole('textbox', { name: 'Edit comment' })).toHaveValue(
      'A newer server edit',
    );
  });

  it.each(['new', 'reply'] as const)(
    'does not recreate a posted %s draft on the final editor flush (M2)',
    async (kind) => {
      const app = await mountComments(<ActivityStream subject="T-1" />);
      const comment = root();
      await screen.findByText('I checked the task links.');
      if (kind === 'reply') {
        const article = document.querySelector<HTMLElement>(`[data-comment-id="${comment.id}"]`);
        if (!article) throw new Error('Missing comment article');
        await userEvent.click(within(article).getByRole('button', { name: 'Reply' }));
      }
      const box =
        kind === 'new' ? await activate() : await screen.findByRole('textbox', { name: 'Reply' });
      type(box, `My posted ${kind}`);
      fireEvent.blur(box);
      const form = box.closest('form');
      if (!form) throw new Error('Missing comment form');
      await userEvent.click(within(form).getByRole('button', { name: 'Submit' }));
      await screen.findByText(`My posted ${kind}`);
      await waitFor(() => {
        expect(screen.queryByText('Sending…')).toBeNull();
      });
      if (kind === 'reply')
        await waitFor(() => {
          expect(screen.queryByRole('textbox', { name: 'Reply' })).toBeNull();
        });
      app.unmount();
      const key = kind === 'new' ? 'new:T-1' : `reply:T-1:${comment.id}`;
      expect(createCommentDrafts(app.services.user).read(key)).toBe('');
      await mountComments(
        <CommentBox
          subject="T-1"
          rows={[]}
          {...(kind === 'reply' ? { parentId: comment.id } : {})}
        />,
      );
      expect(
        kind === 'new' ? await activate() : await screen.findByRole('textbox', { name: 'Reply' }),
      ).toHaveValue('');
    },
  );

  it('keeps the next unsent draft after a successful new comment (M2)', async () => {
    const app = await mountComments(<ActivityStream subject="T-1" />);
    const box = await activate();
    type(box, 'My posted comment');
    await userEvent.click(screen.getByRole('button', { name: 'Submit' }));
    await screen.findByText('My posted comment');
    await waitFor(() => {
      expect(screen.queryByText('Sending…')).toBeNull();
    });
    const next = screen.getByRole('textbox', { name: 'Comment' });
    await waitFor(() => expect(next).not.toHaveAttribute('readonly'));
    type(next, 'The next unsent comment');
    app.unmount();
    expect(createCommentDrafts(app.services.user).read('new:T-1')).toBe('The next unsent comment');
  });
});
