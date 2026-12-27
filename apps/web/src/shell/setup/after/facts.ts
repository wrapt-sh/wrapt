import { unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { auxQueryOptions } from '@/data/bound-queries';
import type { ProjectList } from '@/shell/projects/api';
import { fetchInstance } from '../api';
import { usable } from '../apply/connect';
import { openInvites } from '../apply/run-setup-plan';
import { accountsOf } from '../entry/resumed';
import { fetchEnvironment, fetchPoolBuckets } from '../panel-api';
import type { Use } from '../plan/plan';
import { AGENT_NAME } from '../plan/steps';
import { presetUse } from '../preset-use';

/** What Done says, as the server has it now. A fact that could not be read is `undefined`. */
export interface DoneFacts {
  use: Use | null;
  /** The address people open, when the server knows it. */
  origin: string | undefined;
  /** The default runner, or `null` while no agent can work yet. */
  runner: { kind: string; name: string } | null | undefined;
  /** The agents with an account that works. */
  agents: string[] | undefined;
  /**
   * Whether OpenCode has models on the computer Wrapt runs on, which need no account (OS5d-1);
   * `looking` while the server still asks it.
   */
  localModels: { here: boolean; looking: boolean } | undefined;
  project: { name: string; repos: number } | undefined;
  /** How many invites are open. */
  invited: number | undefined;
}

const orUndefined = <T>(read: Promise<T>): Promise<T | undefined> => read.catch(() => undefined);

async function readProject(api: PlatformApi): Promise<DoneFacts['project']> {
  const list = unwrap(await api.request<ProjectList>('GET', '/api/v1/projects'));
  const project = list.items[0]?.project;
  if (project === undefined) return undefined;
  const bound = unwrap(
    await api.request<{ items: unknown[] }>('GET', '/api/v1/projects/{slug}/resources', {
      pathParams: { slug: project.slug },
      query: { kind: 'github_repo' },
    }),
  );
  return { name: project.name, repos: bound.items.length };
}

interface OpencodeHost {
  agents: {
    agent: string;
    host?: { unavailable?: unknown; check?: string; default_model: string } | null;
  }[];
}

/**
 * Whether OpenCode can work here without an account. The read asks the server to look again
 * (`check`), which it does at most once in ten seconds; Done reads again while it looks.
 */
async function readLocalModels(api: PlatformApi): Promise<DoneFacts['localModels']> {
  const options = unwrap(
    await api.request<OpencodeHost>('GET', '/api/v1/threads/options', {
      query: { check: 'opencode' },
    }),
  );
  const host = options.agents.find(({ agent }) => agent === 'opencode')?.host ?? null;
  return {
    here: host !== null && host.unavailable == null && host.default_model.startsWith('ollama/'),
    looking: host?.check === 'running',
  };
}

export async function readFacts(api: PlatformApi): Promise<DoneFacts> {
  const [instance, environment, buckets, project, invited, localModels] = await Promise.all([
    orUndefined(fetchInstance(api).then(unwrap)),
    orUndefined(fetchEnvironment(api).then(unwrap)),
    orUndefined(fetchPoolBuckets(api).then(unwrap)),
    orUndefined(readProject(api)),
    orUndefined(openInvites(api)),
    orUndefined(readLocalModels(api)),
  ]);
  const runner = environment?.runners.find((profile) => profile.default && profile.enabled);
  return {
    use: presetUse(instance?.preset),
    origin: instance?.public_origin ?? undefined,
    runner:
      environment === undefined
        ? undefined
        : runner === undefined
          ? null
          : { kind: runner.kind, name: runner.name },
    agents:
      buckets === undefined
        ? undefined
        : [...new Set(accountsOf(buckets.filter(usable)).map((account) => AGENT_NAME[account]))],
    localModels,
    project,
    invited: invited?.size,
  };
}

/**
 * While the server looks, Done reads again once a second for 15 seconds, then every five seconds,
 * until a little after the server would call the check lost (75 seconds): 28 reads in 80 seconds.
 */
const QUICK_READS = 15;
const MAX_READS = 28;

/** Whether Done still says that it looks for local models: never after its last read. */
export const stillLooking = (facts: DoneFacts | undefined, reads: number): boolean =>
  facts?.localModels?.looking === true && reads < MAX_READS;

/** Key: `['shell','aux','setup-facts']`. Read again whenever Done is opened. */
export const factsQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<DoneFacts>({
    module: 'shell',
    name: 'setup-facts',
    fetch: async () => ({
      data: await readFacts(api),
      response: new Response(null, { status: 200 }),
    }),
  }),
  staleTime: 0,
  gcTime: 0,
  // A Wrapt that was set up this minute has not looked at OpenCode's models yet.
  refetchInterval: ({
    state,
  }: {
    state: { data?: DoneFacts | undefined; dataUpdateCount: number };
  }) =>
    stillLooking(state.data, state.dataUpdateCount)
      ? state.dataUpdateCount < QUICK_READS
        ? 1000
        : 5000
      : false,
});
