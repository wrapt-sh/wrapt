import type {
  AdminGrantList,
  AdminUser,
  InviteList,
  InviteView,
  Page,
} from '@wrapt/api-client/platform';
import type { FetchResultLike } from '@wrapt/api-client/query';
import { listQueryOptions } from '@/data/bound-queries';
import type { PlatformApi } from '@/data/api';

/** `['shell','list','users']` (plan D15, D23): the first page of `GET /api/v1/admin/users`. */
export const usersQuery = (api: PlatformApi) =>
  listQueryOptions<Page<AdminUser>>({
    module: 'shell',
    collection: 'users',
    fetch: (signal) => api.request<Page<AdminUser>>('GET', '/api/v1/admin/users', { signal }),
  });

/**
 * `['shell','list','users',{every:true}]`: everybody, every page of `GET /api/v1/admin/users` in
 * one list. For a decision about all people: a page that fails fails the read, so a part of the
 * people is never taken for everybody. What refreshes `usersQuery` refreshes this list too.
 */
export const everyUserQuery = (api: PlatformApi) =>
  listQueryOptions<Page<AdminUser>>({
    module: 'shell',
    collection: 'users',
    params: { every: true },
    fetch: async (signal) => {
      const items: AdminUser[] = [];
      let cursor: string | undefined;
      for (;;) {
        const result = await api.request<Page<AdminUser>>('GET', '/api/v1/admin/users', {
          signal,
          query: { limit: 200, cursor },
        });
        if (result.error !== undefined || !result.response.ok || result.data === undefined)
          return { error: result.error, response: result.response };
        items.push(...result.data.items);
        cursor = result.data.next_cursor ?? undefined;
        if (cursor === undefined)
          return { data: { items, next_cursor: null }, response: result.response };
      }
    },
  });

/** `['shell','list','grants']`: the active data-class grants to people (`GET /api/v1/admin/grants`). */
export const grantsQuery = (api: PlatformApi) =>
  listQueryOptions<AdminGrantList>({
    module: 'shell',
    collection: 'grants',
    fetch: (signal) => api.request<AdminGrantList>('GET', '/api/v1/admin/grants', { signal }),
  });

/** Pages followed per state: 20 pages of 100 are 2000 open invites. */
const MAX_INVITE_PAGES = 20;

type InviteResult = FetchResultLike<InviteList>;
const failed = (result: InviteResult) => result.error !== undefined || !result.response.ok;

/** Every page of one state, newest first; the first failing answer stops the walk. */
async function walkInvites(
  api: PlatformApi,
  state: 'pending' | 'expired',
  signal: AbortSignal | undefined,
): Promise<{ first: InviteResult; items: InviteView[] }> {
  let first: InviteResult | undefined;
  const items: InviteView[] = [];
  let cursor: string | undefined;
  for (let page = 0; page < MAX_INVITE_PAGES; page += 1) {
    const result = await api.request<InviteList>('GET', '/api/v1/admin/invites', {
      signal,
      query: { limit: 100, state, cursor },
    });
    first ??= result;
    if (failed(result)) return { first: result, items };
    items.push(...(result.data?.items ?? []));
    cursor = result.data?.next_cursor ?? undefined;
    if (cursor === undefined) break;
  }
  return { first: first as InviteResult, items };
}

/**
 * `['shell','list','invites']`: the open invites of `GET /api/v1/admin/invites`, read with
 * `state=pending` and then `state=expired` (the filter takes one value), each followed to its
 * last page. `email_enabled` comes from the first answer. Rows carry no link: the links of a new
 * or resent invite are shown once and never enter a cache.
 */
export const invitesQuery = (api: PlatformApi) =>
  listQueryOptions<InviteList>({
    module: 'shell',
    collection: 'invites',
    fetch: async (signal) => {
      const pending = await walkInvites(api, 'pending', signal);
      if (failed(pending.first)) return pending.first;
      const expired = await walkInvites(api, 'expired', signal);
      if (failed(expired.first)) return expired.first;
      const data: InviteList = {
        items: [...pending.items, ...expired.items],
        next_cursor: null,
        email_enabled: pending.first.data?.email_enabled ?? true,
      };
      return { data, response: pending.first.response };
    },
  });
