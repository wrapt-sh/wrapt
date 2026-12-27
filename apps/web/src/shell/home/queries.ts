import type { PlatformApi } from '@/data/api';
import { listQueryOptions } from '@/data/bound-queries';
import type { InboxPage } from '@/shell/inbox/api';

/** The rows Needs you shows before *Show N more* (SHL-FR-144). */
export const NEEDS_YOU_ROWS = 5;
/**
 * The items Needs you reads: the first page of Needs action, the Inbox's default page (Home Focus
 * plan D4), so an item with a suggestion further down and *Show N more* have their rows.
 */
export const NEEDS_YOU_LIMIT = 50;

/** Needs you on Home: the first page of Needs action, a plain list distinct from the Inbox's infinite key. */
export function needsYouQuery(api: PlatformApi) {
  const params = { tab: 'needs_action', limit: NEEDS_YOU_LIMIT };
  return {
    ...listQueryOptions({
      module: 'shell',
      collection: 'inbox',
      params,
      fetch: (signal) =>
        api.request<InboxPage>('GET', '/api/v1/inbox/items', { signal, query: params }),
    }),
    gcTime: 0,
  };
}
