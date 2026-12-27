import { toApiError } from '@wrapt/api-client/query';

/** The 409 `reason` codes of an undo in words; a code is never shown. */
const REASONS: Record<string, string> = {
  already_undone: 'This merge was already undone. Close this and reload the record.',
  unmerge_unavailable: 'This merge can no longer be undone.',
  unmerge_window_closed: 'The 90 days to undo this merge have passed.',
  unmerge_conflict:
    'The record changed in a way that clashes with the undo, so it cannot be undone.',
  project_archived: 'This project is archived, so the merge cannot be undone.',
};

/** What went wrong with an undo, in words. */
export function undoRefusal(error: unknown): string {
  const api = toApiError(error);
  const reason = api.problem?.reason;
  if (reason !== undefined && REASONS[reason] !== undefined) return REASONS[reason];
  if (api.status === 403) return 'Only admins can undo a merge.';
  if (api.status === 404) return 'This record or merge was not found. It may have been removed.';
  return 'Could not undo the merge. Try again.';
}
