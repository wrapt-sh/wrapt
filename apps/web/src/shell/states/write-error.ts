import { ApiError } from '@wrapt/api-client/query';

/**
 * A short sentence for a failed write, for inline messages: why it failed and what to do. The
 * write guard's `offline` and `maintenance` kinds say so; a conflict, validation or server
 * answer uses its own detail when it has one.
 */
export function writeErrorMessage(error: unknown, action: string): string {
  if (error instanceof ApiError) {
    switch (error.kind) {
      case 'offline':
        return `Offline: couldn't ${action}. Nothing was sent.`;
      case 'maintenance':
        return `Read-only maintenance: couldn't ${action}. Nothing was sent.`;
      case 'forbidden':
        return `You can't ${action}.`;
      case 'not_found':
        return `Couldn't ${action}: it no longer exists. Reload the list.`;
      case 'validation':
        return error.problem?.detail ?? `Couldn't ${action}: check the details and try again.`;
      case 'rate_limited':
        return `Couldn't ${action}: too many requests. Try again in a moment.`;
      default:
        break;
    }
  }
  return `Couldn't ${action}. Try again.`;
}
