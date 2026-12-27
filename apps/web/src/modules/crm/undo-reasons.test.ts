import { ApiError } from '@wrapt/api-client/query';
import { describe, expect, it } from 'vitest';
import { undoRefusal } from './undo-reasons';

const refused = (status: number, reason?: string) =>
  new ApiError({
    status,
    problem: {
      type: 'about:blank',
      title: 'x',
      status,
      ...(reason === undefined ? {} : { reason }),
    },
  } as never);

describe('undoRefusal', () => {
  it.each([
    ['already_undone', 'This merge was already undone. Close this and reload the record.'],
    ['unmerge_unavailable', 'This merge can no longer be undone.'],
    ['unmerge_window_closed', 'The 90 days to undo this merge have passed.'],
    [
      'unmerge_conflict',
      'The record changed in a way that clashes with the undo, so it cannot be undone.',
    ],
    ['project_archived', 'This project is archived, so the merge cannot be undone.'],
  ])('says %s in a sentence', (reason, sentence) => {
    expect(undoRefusal(refused(409, reason))).toBe(sentence);
  });

  it('says 403 and 404 in words', () => {
    expect(undoRefusal(refused(403))).toBe('Only admins can undo a merge.');
    expect(undoRefusal(refused(404))).toMatch(/not found/);
  });

  it('falls back for an unknown reason or error', () => {
    expect(undoRefusal(refused(409, 'something_new'))).toBe('Could not undo the merge. Try again.');
    expect(undoRefusal(new Error('boom'))).toBe('Could not undo the merge. Try again.');
  });

  it('names no work package, ADR or code', () => {
    for (const reason of [
      'already_undone',
      'unmerge_unavailable',
      'unmerge_window_closed',
      'unmerge_conflict',
      'project_archived',
    ])
      expect(undoRefusal(refused(409, reason))).not.toMatch(/ADR|DR\d|_|[A-Z]{2}\d/);
  });
});
