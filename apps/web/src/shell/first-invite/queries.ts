import type {
  AiPayerView,
  FirstInviteChecklist,
  PooledAcceptance,
} from '@wrapt/api-client/platform';
import { auxQueryOptions } from '@/data/bound-queries';
import type { PlatformApi } from '@/data/api';
import { fetchAiPayer, fetchFirstInvite, fetchPooledAcceptances } from './api';

/** The prefix every read of the checklist is under, for invalidation without an API. */
export const FIRST_INVITE_KEY = ['shell', 'aux', 'first-invite'] as const;

/** Key: `['shell','aux','first-invite']`. Read each time the Invite people dialog opens. */
export const firstInviteQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<FirstInviteChecklist>({
    module: 'shell',
    name: 'first-invite',
    fetch: (signal) => fetchFirstInvite(api, signal),
  }),
  staleTime: 0,
});

/** Key: `['shell','aux','ai-payer']`. */
export const aiPayerQuery = () =>
  auxQueryOptions<AiPayerView>({
    module: 'shell',
    name: 'ai-payer',
    fetch: fetchAiPayer,
  });

/** Key: `['shell','aux','pooled-acceptances']`. Always re-read: the pool section records them too. */
export const pooledAcceptancesQuery = () => ({
  ...auxQueryOptions<PooledAcceptance[]>({
    module: 'shell',
    name: 'pooled-acceptances',
    fetch: fetchPooledAcceptances,
  }),
  staleTime: 0,
});
