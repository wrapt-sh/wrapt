import { describe, expect, it } from 'vitest';
import {
  STATUSES,
  BOARD_STATUSES,
  statusCategory,
  statusLabel,
  cancelReasons,
  cancelReasonLabel,
} from './status';

describe('workflow (A4, ADR-0030, WK1a workflow.rs)', () => {
  it('has seven labelled statuses and exactly Backlog through Done on the board', () => {
    expect(STATUSES.map((s) => [s, statusLabel(s), statusCategory(s)])).toEqual([
      ['suggested', 'Suggested', 'triage'],
      ['backlog', 'Backlog', 'backlog'],
      ['todo', 'To do', 'unstarted'],
      ['in_progress', 'In progress', 'started'],
      ['in_review', 'In review', 'started'],
      ['done', 'Done', 'completed'],
      ['canceled', 'Canceled', 'canceled'],
    ]);
    expect(BOARD_STATUSES).toEqual(['backlog', 'todo', 'in_progress', 'in_review', 'done']);
  });
  it('separates regular cancellation reasons from suggestion reasons including duplicate', () => {
    expect(cancelReasons(false)).toEqual(['wont_do', 'duplicate', 'obsolete']);
    expect(cancelReasons(true)).toEqual(['dismissed', 'superseded', 'stale', 'duplicate']);
    expect(cancelReasons(false).map(cancelReasonLabel)).toEqual([
      "Won't do",
      'Duplicate',
      'Obsolete',
    ]);
  });
});
