import { describe, expect, it } from 'vitest';
import { byOpened, openedOnlyHere } from './opened';
import type { NoteSummary, OpenedPage } from './types';

const page = (key: string, opened_at: string): OpenedPage => ({
  note: { key, title: key } as NoteSummary,
  opened_at,
});
const keys = (rows: OpenedPage[]) => rows.map((row) => row.note.key);

describe('the order of Recents', () => {
  const rows = [page('N-1', '2026-10-20T08:00:00Z'), page('N-2', '2026-10-20T07:00:00Z')];

  it('puts a page reopened in this tab first, before the server records it again', () => {
    const at = Date.parse('2026-10-20T08:02:00Z');
    const shown = byOpened(rows, new Map([['N-2', at]]));
    expect(keys(shown)).toEqual(['N-2', 'N-1']);
    expect(shown[0]?.opened_at).toBe('2026-10-20T08:02:00.000Z');
  });

  it("keeps the server's order and times otherwise (opened later on another device)", () => {
    const at = Date.parse('2026-10-20T06:00:00Z');
    expect(byOpened(rows, new Map([['N-2', at]]))).toEqual(rows);
  });

  it('names the pages only this tab opened, the newest first and no more than fit', () => {
    const here = new Map([
      ['N-1', 5],
      ['N-7', 1],
      ['N-8', 3],
      ['N-9', 2],
      ['LIBRARY', 4],
    ]);
    expect(openedOnlyHere(rows, here, 2)).toEqual(['N-8', 'N-9']);
  });
});
