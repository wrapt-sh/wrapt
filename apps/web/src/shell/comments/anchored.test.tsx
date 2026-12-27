import { commentWrites, mountComments, setupCommentTests } from './test-helpers';
import { act, fireEvent, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockComments, type MockComment } from '@/mocks/comments';
import { ActivityStream } from './ActivityStream';
import { useCommentThreads, useResolveThread } from './anchored';

setupCommentTests();

const first = (): MockComment => {
  const row = [...(mockComments.items.get('T-1')?.values() ?? [])][0];
  if (!row) throw new Error('Missing comment fixture');
  return row;
};
type Anchor = NonNullable<MockComment['anchor']>;
const itemAnchor = { item: 'item1' } as unknown as Anchor;
/** Adds an anchored root (and optionally a reply) to T-1, after the fixture's comments. */
function seedAnchored(anchor: unknown, extra: Partial<MockComment> = {}) {
  const root: MockComment = {
    ...first(),
    id: '0198f0c0-2000-7000-8000-0000000000a1',
    anchor: anchor as Exclude<MockComment['anchor'], undefined>,
    body_md: 'Anchored question',
    created_at: '2026-10-24T09:00:00Z',
    resolved_at: null,
    resolved_by: null,
    ...extra,
  };
  const reply: MockComment = {
    ...first(),
    id: '0198f0c0-2000-7000-8000-0000000000a2',
    parent_id: root.id,
    anchor: null,
    body_md: 'Anchored answer',
    created_at: '2026-10-24T09:01:00Z',
  };
  const items = mockComments.items.get('T-1');
  items?.set(root.id, root);
  items?.set(reply.id, reply);
  return { root, reply };
}
const type = (box: HTMLElement, value: string) => fireEvent.input(box, { target: { value } });

describe('anchored comments (BRD-FR-39)', () => {
  it('creates the first comment of a thread with the anchor and no parent', async () => {
    await mountComments(
      <ActivityStream subject="T-1" variant="thread" anchor={{ item: 'item1' }} />,
    );
    await userEvent.click(await screen.findByRole('button', { name: /^Comment/ }));
    const box = await screen.findByRole('textbox', { name: 'Comment' });
    type(box, 'Pinned to the item');
    fireEvent.keyDown(box, { key: 'Enter', metaKey: true });
    await waitFor(() => {
      expect(commentWrites()).toHaveLength(1);
    });
    const body = commentWrites()[0]?.body as Record<string, unknown>;
    expect(body).toMatchObject({
      subject: 'T-1',
      body_md: 'Pinned to the item',
      anchor: { item: 'item1' },
    });
    expect(body).not.toHaveProperty('parent_id');
    const stored = [...(mockComments.items.get('T-1')?.values() ?? [])].find(
      (row) => row.body_md === 'Pinned to the item',
    );
    expect(stored?.anchor).toEqual({ item: 'item1' });
  });

  it('creates a point-anchored thread with {x,y}', async () => {
    await mountComments(
      <ActivityStream subject="T-1" variant="thread" anchor={{ x: 120.5, y: -40 }} />,
    );
    await userEvent.click(await screen.findByRole('button', { name: /^Comment/ }));
    const box = await screen.findByRole('textbox', { name: 'Comment' });
    type(box, 'Pinned to a point');
    fireEvent.keyDown(box, { key: 'Enter', metaKey: true });
    await waitFor(() => {
      expect(commentWrites()).toHaveLength(1);
    });
    expect(commentWrites()[0]?.body).toMatchObject({ anchor: { x: 120.5, y: -40 } });
  });

  it('shows only the anchored thread, and replies to it without an anchor', async () => {
    const { root } = seedAnchored({ item: 'item1' });
    await mountComments(
      <ActivityStream subject="T-1" variant="thread" anchor={{ item: 'item1' }} />,
    );
    expect(await screen.findByText('Anchored question')).toBeInTheDocument();
    expect(screen.getByText('Anchored answer')).toBeInTheDocument();
    expect(screen.queryByText('I checked the task links.')).toBeNull();
    const box = await screen.findByRole('textbox', { name: 'Reply' });
    type(box, 'A follow-up');
    fireEvent.keyDown(box, { key: 'Enter', metaKey: true });
    await waitFor(() => {
      expect(commentWrites()).toHaveLength(1);
    });
    const body = commentWrites()[0]?.body as Record<string, unknown>;
    expect(body).toMatchObject({ parent_id: root.id, body_md: 'A follow-up' });
    expect(body).not.toHaveProperty('anchor');
  });

  it('with a root id shows that thread only, though others share the anchor, and replies to it', async () => {
    seedAnchored({ item: 'item1' });
    const second: MockComment = {
      ...first(),
      id: '0198f0c0-2000-7000-8000-0000000000b1',
      anchor: itemAnchor,
      body_md: 'Second question',
      created_at: '2026-10-24T10:00:00Z',
      resolved_at: null,
      resolved_by: null,
    };
    mockComments.items.get('T-1')?.set(second.id, second);
    await mountComments(
      <ActivityStream
        subject="T-1"
        variant="thread"
        anchor={{ item: 'item1' }}
        rootId={second.id}
      />,
    );
    expect(await screen.findByText('Second question')).toBeInTheDocument();
    expect(screen.queryByText('Anchored question')).toBeNull();
    expect(screen.queryByText('Anchored answer')).toBeNull();
    const box = await screen.findByRole('textbox', { name: 'Reply' });
    type(box, 'To the second');
    fireEvent.keyDown(box, { key: 'Enter', metaKey: true });
    await waitFor(() => {
      expect(commentWrites()).toHaveLength(1);
    });
    const body = commentWrites()[0]?.body as Record<string, unknown>;
    expect(body).toMatchObject({ parent_id: second.id, body_md: 'To the second' });
    expect(body).not.toHaveProperty('anchor');
  });

  // The 20 s timeout is a hang guard, not a speed gate: mounting the editor and two writes passed
  // the 5 s default on busy CI runners.
  it('with a null root id starts a new thread at the anchor and reports its root', async () => {
    seedAnchored({ item: 'item1' });
    const created: string[] = [];
    await mountComments(
      <ActivityStream
        subject="T-1"
        variant="thread"
        anchor={{ item: 'item1' }}
        rootId={null}
        onThreadCreated={(id) => created.push(id)}
      />,
    );
    await userEvent.click(await screen.findByRole('button', { name: /^Comment/ }));
    expect(screen.queryByText('Anchored question')).toBeNull();
    const box = await screen.findByRole('textbox', { name: 'Comment' });
    type(box, 'Another thread');
    fireEvent.keyDown(box, { key: 'Enter', metaKey: true });
    await waitFor(() => {
      expect(commentWrites()).toHaveLength(1);
    });
    const body = commentWrites()[0]?.body as Record<string, unknown>;
    expect(body).toMatchObject({ body_md: 'Another thread', anchor: { item: 'item1' } });
    expect(body).not.toHaveProperty('parent_id');
    await waitFor(() => {
      expect(created).toHaveLength(1);
    });
    // One post reports one thread, once: let any queued cache checks run, then recount.
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(created).toHaveLength(1);
    expect(commentWrites()).toHaveLength(1);
  }, 20_000);

  it('with a null anchor shows only unanchored threads, and posts without an anchor', async () => {
    seedAnchored({ item: 'item1' });
    await mountComments(<ActivityStream subject="T-1" anchor={null} />);
    expect(await screen.findByText('I checked the task links.')).toBeInTheDocument();
    expect(screen.queryByText('Anchored question')).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: /^Comment Write a comment/ }));
    const box = await screen.findByRole('textbox', { name: 'Comment' });
    type(box, 'Board level');
    fireEvent.keyDown(box, { key: 'Enter', metaKey: true });
    await waitFor(() => {
      expect(commentWrites()).toHaveLength(1);
    });
    expect(commentWrites()[0]?.body).not.toHaveProperty('anchor');
  });

  it('without an anchor prop keeps today’s body and shows everything', async () => {
    seedAnchored({ item: 'item1' });
    await mountComments(<ActivityStream subject="T-1" />);
    expect(await screen.findByText('Anchored question')).toBeInTheDocument();
    expect(screen.getByText('I checked the task links.')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: /^Comment Write a comment/ }));
    const box = await screen.findByRole('textbox', { name: 'Comment' });
    type(box, 'Plain');
    fireEvent.keyDown(box, { key: 'Enter', metaKey: true });
    await waitFor(() => {
      expect(commentWrites()).toHaveLength(1);
    });
    expect(commentWrites()[0]?.body).toEqual({ subject: 'T-1', body_md: 'Plain' });
  });
});

function Probe() {
  const { threads } = useCommentThreads('T-1');
  const resolver = useResolveThread('T-1');
  const anchored = threads.filter((t) => t.root.anchor != null);
  return (
    <div>
      <p data-testid="state">
        {anchored.map((t) => `${t.root.id.slice(-2)}:${t.root.resolved_at ? 'closed' : 'open'}`)}
      </p>
      {anchored.map((t) => (
        <span key={t.root.id}>
          <button
            onClick={() => {
              resolver.mutate({ id: t.root.id, resolved: true });
            }}
          >
            close {t.root.id.slice(-2)}
          </button>
          <button
            onClick={() => {
              resolver.mutate({ id: t.root.id, resolved: false });
            }}
          >
            reopen {t.root.id.slice(-2)}
          </button>
        </span>
      ))}
    </div>
  );
}

describe('closing and reopening a thread', () => {
  it('posts :close and :reopen for the root and refetches the subject', async () => {
    seedAnchored({ item: 'item1' });
    await mountComments(<Probe />);
    await waitFor(() => {
      expect(screen.getByTestId('state')).toHaveTextContent('a1:open');
    });
    await userEvent.click(screen.getByRole('button', { name: 'close a1' }));
    await waitFor(() => {
      expect(screen.getByTestId('state')).toHaveTextContent('a1:closed');
    });
    const close = commentWrites()[0];
    expect(close).toMatchObject({
      method: 'POST',
      path: '/api/v1/comments/0198f0c0-2000-7000-8000-0000000000a1:close',
    });
    expect(close?.idempotencyKey).toBeTruthy();
    await userEvent.click(screen.getByRole('button', { name: 'reopen a1' }));
    await waitFor(() => {
      expect(screen.getByTestId('state')).toHaveTextContent('a1:open');
    });
    expect(commentWrites()[1]).toMatchObject({
      method: 'POST',
      path: '/api/v1/comments/0198f0c0-2000-7000-8000-0000000000a1:reopen',
    });
  });

  it('shows another session’s close after its notice, without a local action', async () => {
    const { root } = seedAnchored({ item: 'item1' });
    const app = await mountComments(<Probe />, { realtime: true });
    await waitFor(() => {
      expect(screen.getByTestId('state')).toHaveTextContent('a1:open');
    });
    mockComments.items
      .get('T-1')
      ?.set(root.id, { ...root, version: root.version + 1, resolved_at: '2026-10-25T10:00:00Z' });
    act(() => {
      app.socket.emit({
        t: 'notify',
        sub: app.socket.subId('activity:T-1') ?? '',
        kind: 'comments.comment.closed',
        ref: 'T-1',
        id: root.id,
      });
    });
    await waitFor(() => {
      expect(screen.getByTestId('state')).toHaveTextContent('a1:closed');
    });
  });
});
