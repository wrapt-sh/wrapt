import { toApiError } from '@wrapt/api-client/query';

/** The 409 `reason` codes of a merge in words; a code is never shown. */
const REASONS: Record<string, string> = {
  status:
    'One of these records was already merged or is in the trash. Close this and open the current one.',
  project: 'These records are in different projects, so they cannot be merged.',
  acl_mismatch: 'These records are visible to different people, so they cannot be merged.',
  project_archived: 'This project is archived, so its records cannot be merged.',
};

/** What went wrong with a merge, in words. */
export function mergeRefusal(error: unknown): string {
  const api = toApiError(error);
  const reason = api.problem?.reason;
  if (reason !== undefined && REASONS[reason] !== undefined) return REASONS[reason];
  if (api.status === 403) return 'Only admins who can change both records can merge them.';
  if (api.status === 404) return 'One of these records was not found. It may have been removed.';
  return 'Could not merge. Try again.';
}
