/**
 * Decorators and a canned API for the stories of Settings and Admin: a `QueryClient` seeded with
 * data (no network), the data layer installed over it, and an API that answers from a table.
 * Stories only; the app never imports this.
 */
import type { FetchResultLike } from '@wrapt/api-client/query';
import type { Decorator } from '@storybook/react-vite';
import { QueryClientProvider, type QueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { createApiFromRequest, type HttpMethod, type PlatformApi } from '@/data/api';
import { setDataLayer } from '@/data/current';
import { createDataLayer } from '@/data/layer';
import { createAppQueryClient } from '@/data/query-client';
import type { ShellServices } from '@/shell/services';

/** A successful answer for `createStoryApi`. */
export function answer<T>(data: T, status = 200): FetchResultLike<T> {
  return { data, response: new Response(null, { status }) };
}

/** A problem+json answer for `createStoryApi` (ADR-0004), for example `problem(403, 'step_up_required')`. */
export function problem(status: number, code: string, detail?: string): FetchResultLike<never> {
  return {
    error: {
      type: `https://wrapt.example/problems/${code}`,
      title: code,
      status,
      code,
      ...(detail === undefined ? {} : { detail }),
    },
    response: new Response(null, { status }),
  };
}

type StoryRequestOptions = Parameters<PlatformApi['request']>[2];

/** A handler may read the request's options, for example `options?.query?.status`. */
export type StoryRoutes = Partial<
  Record<string, (options?: StoryRequestOptions) => FetchResultLike | Promise<FetchResultLike>>
>;

/**
 * An API over a table of `'METHOD /api/v1/path'` answers; a request with no entry never settles
 * (a story of the loading state), so list one to fail it instead.
 */
export function createStoryApi(routes: StoryRoutes): PlatformApi {
  return createApiFromRequest(
    <T,>(method: HttpMethod, path: string, options?: StoryRequestOptions) => {
      const handler = routes[`${method} ${path}`];
      if (!handler) return new Promise<FetchResultLike<T>>(() => undefined);
      return Promise.resolve(handler(options)) as Promise<FetchResultLike<T>>;
    },
  );
}

/**
 * Wraps a story in a `QueryClient` (no retries) that `seed` fills, with the data layer installed
 * for the shell's services. Seeded entries are fresh, so a seeded story never fetches.
 */
export function withQueries(
  services: ShellServices,
  seed: (client: QueryClient) => void = () => undefined,
): Decorator {
  return (Story) => {
    const [client] = useState(() => {
      const created = createAppQueryClient();
      const defaults = created.getDefaultOptions();
      created.setDefaultOptions({ ...defaults, queries: { ...defaults.queries, retry: false } });
      setDataLayer(
        createDataLayer(created, {
          registry: services.registry,
          viewer: () => ({ role: services.user.role, features: services.features }),
        }),
      );
      seed(created);
      return created;
    });
    return (
      <QueryClientProvider client={client}>
        <Story />
      </QueryClientProvider>
    );
  };
}
