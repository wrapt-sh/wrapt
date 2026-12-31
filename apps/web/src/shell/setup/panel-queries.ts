import { newIdempotencyKey } from '@wrapt/api-client/query';
import { useMutation } from '@tanstack/react-query';
import type { PlatformApi } from '@/data/api';
import { auxQueryOptions, infiniteListQueryOptions, invalidateQueries } from '@/data/bound-queries';
import { guardedMutationFn } from '@/data/write-guard';
import { useShellServices } from '@/shell/services';
import {
  changeDemo,
  fetchDemo,
  fetchRepoPage,
  type DemoReport,
  type DemoStatus,
  type RepoPage,
} from './panel-api';

/** The sample data each module holds. Key: `['shell','aux','setup-demo']`. Read on every visit. */
export const setupDemoQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<DemoStatus>({
    module: 'shell',
    name: 'setup-demo',
    fetch: (signal) => fetchDemo(api, signal),
  }),
  staleTime: 0,
});

/** Whether there is sample data to add. The sample loop writes into Notes, so Loops alone has none. */
export const hasSamples = ({ modules }: DemoStatus): boolean =>
  modules.some(({ module }) => module !== 'loops');

/** The key prefix of every repository list of the step (any search text), for invalidation. */
export const SETUP_REPOS_KEY = ['shell', 'list', 'setup-repos'] as const;

/**
 * The repositories an admin may bind, for the first project: pages of 50 from the GitHub
 * connection or the server's allow-list, narrowed by `q`. Key:
 * `['shell','list','setup-repos',{project,q}]`.
 */
export const setupReposQuery = (api: PlatformApi, project: string | undefined, q = '') => ({
  ...infiniteListQueryOptions({
    module: 'shell',
    collection: 'setup-repos',
    params: { project: project ?? null, q },
    initialPageParam: null as string | null,
    fetch: (cursor, signal) => fetchRepoPage(api, project, q, cursor, signal),
    getNextPageParam: (page: RepoPage) => page.next_cursor ?? undefined,
  }),
  staleTime: 0,
});

/** Adds or removes the sample data. */
export function useChangeDemo() {
  const { api } = useShellServices();
  return useMutation<DemoReport, Error, 'apply' | 'remove'>({
    mutationFn: guardedMutationFn((action: 'apply' | 'remove') =>
      changeDemo(api, action, newIdempotencyKey()),
    ),
    retry: false,
    onSettled: () => {
      void invalidateQueries({ queryKey: setupDemoQuery(api).queryKey });
    },
  });
}
