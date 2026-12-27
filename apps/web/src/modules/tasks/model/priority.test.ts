import { describe, expect, it } from 'vitest';
import { PRIORITIES, priorityLabel, priorityRank } from './priority';
describe('priorities (A4)', () => {
  it('orders urgency with none last, independently of storage numbering', () => {
    expect(PRIORITIES.map((p) => [p, priorityLabel(p), priorityRank(p)])).toEqual([
      ['urgent', 'Urgent', 1],
      ['high', 'High', 2],
      ['medium', 'Medium', 3],
      ['low', 'Low', 4],
      ['none', 'No priority', 5],
    ]);
  });
});
