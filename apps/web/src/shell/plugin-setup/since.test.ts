import { expect, it } from 'vitest';
import { sinceText } from './since';

it.each([
  ['2026-10-20T10:00:00Z', 'just now'],
  ['2026-10-20T09:55:00Z', '5 min ago'],
  ['2026-10-20T07:00:00Z', '3 h ago'],
  ['2026-10-19T08:00:00Z', 'yesterday'],
  ['2026-10-16T08:00:00Z', '4 days ago'],
  // The clock of the server may be ahead.
  ['2026-10-20T10:00:09Z', 'just now'],
])('says when %s was', (iso, words) => {
  expect(sinceText(iso, Date.parse('2026-10-20T10:00:30Z'))).toBe(words);
});
