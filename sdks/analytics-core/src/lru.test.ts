import { describe, expect, it } from 'vitest';
import { GroupMemory, LruMap } from './lru.ts';

describe('LruMap', () => {
  it('evicts the least recently used entry beyond capacity', () => {
    const m = new LruMap<string, number>(2);
    m.set('a', 1);
    m.set('b', 2);
    expect(m.get('a')).toBe(1); // a is now most recent
    m.set('c', 3);
    expect(m.has('b')).toBe(false);
    expect(m.get('a')).toBe(1);
    expect(m.get('c')).toBe(3);
    expect(m.size).toBe(2);
  });
  it('overwriting refreshes recency and does not grow', () => {
    const m = new LruMap<string, number>(2);
    m.set('a', 1);
    m.set('b', 2);
    m.set('a', 10);
    m.set('c', 3);
    expect(m.get('a')).toBe(10);
    expect(m.has('b')).toBe(false);
    expect(m.size).toBe(2);
  });
  it('rejects a capacity below one', () => {
    expect(() => new LruMap(0)).toThrow();
  });
  it('supports delete and clear', () => {
    const m = new LruMap<string, number>(3);
    m.set('a', 1);
    expect(m.delete('a')).toBe(true);
    expect(m.get('a')).toBeUndefined();
    m.set('b', 1);
    m.clear();
    expect(m.size).toBe(0);
  });
});

describe('GroupMemory', () => {
  it('remembers groups per user and per anonymous id', () => {
    const g = new GroupMemory(10);
    expect(g.lookup({ userId: 'u1' })).toBeUndefined();
    g.remember({ userId: 'u1' }, 'account', 'acme');
    expect(g.lookup({ userId: 'u1' })).toEqual({ groupId: 'acme', groups: { account: 'acme' } });
    expect(g.lookup({ userId: 'u2' })).toBeUndefined();
    g.remember({ anonymousId: 'anon' }, 'account', 'beta');
    expect(g.lookup({ anonymousId: 'anon' })?.groupId).toBe('beta');
  });
  it('only the account type sets groupId; other types appear in groups only', () => {
    const g = new GroupMemory(10);
    g.remember({ userId: 'u1' }, 'team', 'core');
    expect(g.lookup({ userId: 'u1' })).toEqual({ groups: { team: 'core' } });
    g.remember({ userId: 'u1' }, 'account', 'acme');
    expect(g.lookup({ userId: 'u1' })).toEqual({
      groupId: 'acme',
      groups: { team: 'core', account: 'acme' },
    });
  });
  it('is bounded', () => {
    const g = new GroupMemory(2);
    g.remember({ userId: 'a' }, 'account', '1');
    g.remember({ userId: 'b' }, 'account', '2');
    g.remember({ userId: 'c' }, 'account', '3');
    expect(g.lookup({ userId: 'a' })).toBeUndefined();
    expect(g.size).toBe(2);
  });
  it('prefers userId and returns nothing without an identity', () => {
    const g = new GroupMemory(5);
    g.remember({}, 'account', 'x');
    expect(g.size).toBe(0);
    expect(g.lookup({})).toBeUndefined();
  });
});
