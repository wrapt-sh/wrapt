import { describe, expect, it } from 'vitest';
import { generateKeyBetween } from 'fractional-indexing';
import { canReorder, moveWithAnchors } from './rank';
describe('manual ranks and anchors (A5, D10)', () => {
  const after = { key: 'T-1', status: 'todo' as const, rank: 'a0' };
  const before = { key: 'T-2', status: 'todo' as const, rank: 'a1' };
  it('generates between, top, bottom and empty-column overlay ranks', () => {
    expect(moveWithAnchors('todo', { after, before })).toEqual({
      body: { status: 'todo', after: 'T-1', before: 'T-2' },
      fields: { status: 'todo', rank: generateKeyBetween('a0', 'a1') },
    });
    expect(moveWithAnchors('todo', { before }).fields.rank).toBe(generateKeyBetween(null, 'a1'));
    expect(moveWithAnchors('todo', { after }).fields.rank).toBe(generateKeyBetween('a0', null));
    expect(moveWithAnchors('todo', {}).fields.rank).toBe('a0');
  });
  it('keeps anchors but gives no rank for equal, reversed or invalid neighbours', () => {
    for (const rank of ['a0', 'Zz', 'invalid!'])
      expect(moveWithAnchors('todo', { after, before: { ...before, rank } }).fields).toEqual({
        status: 'todo',
      });
  });
  it('sends anchors only from the target status and can send a status-only move', () => {
    const result = moveWithAnchors('todo', { after: { ...after, status: 'done' }, before });
    expect(result.body).toEqual({ status: 'todo', before: 'T-2' });
    expect(result.fields.rank).toBe(generateKeyBetween(null, 'a1'));
    expect(moveWithAnchors('done', { after, before }, false)).toEqual({
      body: { status: 'done' },
      fields: { status: 'done' },
    });
  });
  it('allows reorder only in status groups with manual ordering', () => {
    expect(canReorder('status', 'manual')).toBe(true);
    for (const group of ['assignee', 'priority', 'type', 'none'])
      expect(canReorder(group, 'manual')).toBe(false);
    expect(canReorder('status', 'priority')).toBe(false);
  });
});
