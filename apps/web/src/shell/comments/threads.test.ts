import { describe, expect, it } from 'vitest';
import { seedMockComments } from '@/mocks/comments';
import { buildThreads } from './threads';
import type { CommentDto } from './api';

describe('comment threads @SHL-FR-30 @SHL-FR-32', () => {
  it('orders roots and replies, flattens replies to replies and keeps tombstones and orphans', () => {
    const rows = seedMockComments('T-1', 6) as CommentDto[];
    const [root, reply, nested, orphan, deleted, child] = rows;
    if (!root || !reply || !nested || !orphan || !deleted || !child) throw new Error('fixture');
    reply.parent_id = root.id;
    nested.parent_id = reply.id;
    orphan.parent_id = 'missing';
    deleted.deleted_at = deleted.created_at;
    deleted.body_md = '';
    child.parent_id = deleted.id;
    const threads = buildThreads([...rows].reverse());
    expect(threads.map((t) => t.root.id)).toEqual([root.id, orphan.id, deleted.id]);
    expect(threads[0]?.replies.map((c) => c.id)).toEqual([reply.id, nested.id]);
    expect(threads[1]?.orphan).toBe(true);
    expect(threads[2]?.replies).toEqual([child]);
  });

  it('keeps the newest root and a new reply to the oldest root across 2,200 comments and 11 pages', () => {
    const rows = seedMockComments('T-1', 2200) as CommentDto[];
    const oldest = rows[0],
      reply = rows.at(-1),
      newest = rows.at(-2);
    if (!oldest || !reply || !newest) throw new Error('fixture');
    reply.parent_id = oldest.id;
    const pages = Array.from({ length: 11 }, (_, i) => rows.slice(i * 200, (i + 1) * 200));
    const threads = buildThreads(pages.flat());
    expect(threads).toHaveLength(2199);
    expect(threads.at(-1)?.root.id).toBe(newest.id);
    expect(threads[0]?.replies).toEqual([reply]);
  });

  it('terminates on malformed parent cycles without losing comments', () => {
    const rows = seedMockComments('T-1', 2) as CommentDto[];
    if (!rows[0] || !rows[1]) throw new Error('fixture');
    rows[0].parent_id = rows[1].id;
    rows[1].parent_id = rows[0].id;
    const threads = buildThreads(rows);
    expect(threads.flatMap((t) => [t.root, ...t.replies])).toHaveLength(2);
  });
});
