import { unwrap } from '@wrapt/api-client/query';
import type { AiPayerView } from '@wrapt/api-client/platform';
import type { PlatformApi } from '@/data/api';
import { auxQueryOptions } from '@/data/bound-queries';
import type { PluginList } from '@/shell/admin/plugins/api';
import { fetchInstance } from '../api';
import { usable } from '../apply/connect';
import { openInvites } from '../apply/run-setup-plan';
import {
  fetchEnvironment,
  fetchLocalRunner,
  fetchPoolBuckets,
  fetchProviders,
  fetchSignup,
  type BucketProvider,
  type PoolBucket,
} from '../panel-api';
import { PLUGIN_GROUPS } from '../plan/catalog';
import { peopleFacts, type PeopleFact } from '../plan/people';
import { blankPlan, withUse, type CredentialAccount, type SetupPlan, type Use } from '../plan/plan';
import { presetUse } from '../preset-use';
import type { ResumedSetup } from './SetupFlow';

/** What a pending Wrapt has already, as answers (plan D3, case 3). */
export interface Resumed {
  use: Use | null;
  plan: SetupPlan;
  existing: ResumedSetup;
  facts: PeopleFact[];
}

const ACCOUNT_OF: Partial<Record<BucketProvider, CredentialAccount>> = {
  anthropic: 'claude',
  openai: 'codex',
  anthropic_api: 'opencode-anthropic',
  openai_api: 'opencode-openai',
};

/** The accounts among these buckets, once each. */
export const accountsOf = (buckets: readonly PoolBucket[]): CredentialAccount[] => [
  ...new Set(buckets.flatMap((bucket) => ACCOUNT_OF[bucket.provider] ?? [])),
];

const TILES = PLUGIN_GROUPS.flatMap((group) => group.plugins.map((plugin) => plugin.id));

/** Reads everything the questions show for a setup that was interrupted. */
export async function readResumed(
  api: PlatformApi,
  userId: string,
  signal?: AbortSignal,
): Promise<Resumed> {
  const [instance, plugins, buckets, signup, providers, runner, environment, payer, invited] =
    await Promise.all([
      fetchInstance(api, signal).then(unwrap),
      api.request<PluginList>('GET', '/api/v1/plugins', { signal }).then(unwrap),
      fetchPoolBuckets(api, signal).then(unwrap),
      fetchSignup(api, signal).then(unwrap),
      fetchProviders(api, signal).then(unwrap),
      // A server without the local runner has no such route.
      fetchLocalRunner(api, signal).then((answer) =>
        answer.response.status === 404 ? null : unwrap(answer),
      ),
      fetchEnvironment(api, signal).then(unwrap),
      api.request<AiPayerView>('GET', '/api/v1/admin/ai-payer', { signal }).then(unwrap),
      openInvites(api),
    ]);

  const use = presetUse(instance.preset);
  const working = buckets.filter(usable);
  const company = working.filter((bucket) => bucket.sharing === 'org_seat');
  const personal = working.filter(
    (bucket) => bucket.sharing !== 'org_seat' && bucket.holder_id === userId,
  );
  const choice = payer.choice === 'bring_your_own' ? null : (payer.choice ?? null);
  const base = use === null ? blankPlan() : withUse(blankPlan(), use);
  return {
    use,
    plan: {
      ...base,
      // Before the preset is applied the server still has the plugins of no choice at all.
      ...(instance.preset_applied
        ? {
            plugins: TILES.filter((id) =>
              plugins.items.some((plugin) => plugin.id === id && plugin.state === 'enabled'),
            ),
          }
        : {}),
      ...(use === 'team' ? { payer: choice, payerAccepted: choice === 'pooled_seats' } : {}),
    },
    existing: {
      companyAccount: company.length > 0,
      anyAccount: working.length > 0,
      // The managed runner's own state decides while it is on: its profile stays the default
      // after a failure, and Continue on the agents screen then starts it again.
      foldersOn:
        runner?.enabled === true
          ? runner.state === 'running'
          : environment.runners.some((profile) => profile.default && profile.kind === 'host'),
      connected: { personal: accountsOf(personal), company: accountsOf(company) },
      invited: [...invited],
    },
    facts: peopleFacts({
      password: providers.items.some((p) => p.kind === 'password' && p.enabled),
      providers: providers.items
        .filter((p) => p.kind !== 'password' && p.enabled)
        .map((p) => ({ id: p.id, name: p.display_name })),
      mode: instance.preset_applied ? signup.mode : 'invite',
      domains: signup.domains,
    }),
  };
}

/** Key: `['shell','aux','setup-resumed']`. Read again on every visit. */
export const resumedQuery = (api: PlatformApi, userId: string) => ({
  ...auxQueryOptions<Resumed>({
    module: 'shell',
    name: 'setup-resumed',
    fetch: async (signal) => ({
      data: await readResumed(api, userId, signal),
      response: new Response(null, { status: 200 }),
    }),
  }),
  staleTime: 0,
  gcTime: 0,
});
