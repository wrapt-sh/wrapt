import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { MAX_REMEMBERED_ROWS, NOTES_TREE_KEY, readTreeRows, writeTreeRows } from './tree-memory';

const maya = { id: 'u-maya', role: 'member' } as const;
const stored = () => JSON.parse(localStorage.getItem(NOTES_TREE_KEY) ?? 'null') as unknown;

beforeEach(() => {
  localStorage.clear();
});
afterEach(() => {
  vi.restoreAllMocks();
});

describe('the remembered tree rows', () => {
  it('keeps only what differs from the default, and reads it back', () => {
    writeTreeRows(
      maya,
      new Map([
        ['section:teamspaces', true],
        ['space:a', false],
        ['N-1', true],
        ['N-2', false],
      ]),
    );
    expect(stored()).toEqual({ user: 'u-maya', open: ['N-1'], closed: ['space:a'] });
    expect([...readTreeRows(maya)]).toEqual([
      ['space:a', false],
      ['N-1', true],
    ]);
  });

  it("drops another person's rows unread, and keeps nothing for a guest", () => {
    writeTreeRows(maya, new Map([['N-1', true]]));
    expect(readTreeRows({ id: 'u-tom', role: 'member' }).size).toBe(0);
    expect(stored()).toBeNull();
    const guest = { id: 'u-guest', role: 'guest' } as const;
    writeTreeRows(guest, new Map([['N-1', true]]));
    expect(stored()).toBeNull();
  });

  it('keeps the newest rows only', () => {
    const many = new Map(
      Array.from({ length: MAX_REMEMBERED_ROWS + 3 }, (_, i) => [`N-${String(i)}`, true] as const),
    );
    writeTreeRows(maya, many);
    const rows = readTreeRows(maya);
    expect(rows.size).toBe(MAX_REMEMBERED_ROWS);
    expect(rows.has('N-2')).toBe(false);
    expect(rows.has('N-3')).toBe(true);
  });

  it('reads nothing from a broken value or a blocked storage', () => {
    localStorage.setItem(NOTES_TREE_KEY, '{');
    expect(readTreeRows(maya).size).toBe(0);
    localStorage.setItem(NOTES_TREE_KEY, JSON.stringify({ user: 'u-maya', open: 7, closed: [1] }));
    expect(readTreeRows(maya).size).toBe(0);
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('blocked');
    });
    expect(() => {
      writeTreeRows(maya, new Map([['N-1', true]]));
    }).not.toThrow();
  });
});
