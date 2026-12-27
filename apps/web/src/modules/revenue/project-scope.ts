import {
  auxQueryOptions as sdkAuxQueryOptions,
  currentProjectSlug,
  listQueryOptions as sdkListQueryOptions,
  moduleRequest as sdkModuleRequest,
  type HttpMethod,
  type PlatformPath,
  type RequestOptions,
} from '@/shell/sdk';

/*
 * The project of the current screen (ADR-0112, PJ7). While project isolation is on, the module's
 * scoped reads and writes send the current project's slug as `project`, and the slug is part of
 * every query key of the module (plan decision 16), so switching projects never shows another
 * project's cached rows. While isolation is off, `currentProjectSlug()` is `undefined`: nothing is
 * sent and the keys are the ones they always were.
 *
 * `auxQueryOptions`, `listQueryOptions` and `moduleRequest` below are the SDK's, with that one
 * addition. The slug is read when the options are built and pinned for the request the options
 * make, so a refetch of a key never sends another project's slug.
 */

/** The `METHOD path` pairs of this module's calls that take a `project` query parameter. */
const TAKES_PROJECT: ReadonlySet<string> = new Set([
  'GET /api/v1/revenue/cashflow',
  'GET /api/v1/revenue/catalog',
  'GET /api/v1/revenue/catalog/prices',
  'GET /api/v1/revenue/churn',
  'GET /api/v1/revenue/cohorts',
  'POST /api/v1/revenue/customers/{source}/{customer_id}:acceptSuggestion',
  'POST /api/v1/revenue/customers/{source}/{customer_id}:link',
  'POST /api/v1/revenue/customers/{source}/{customer_id}:unlink',
  'GET /api/v1/revenue/customers/{source}/{customer_id}',
  'GET /api/v1/revenue/customers',
  'GET /api/v1/revenue/exclusions',
  'GET /api/v1/revenue/metered',
  'GET /api/v1/revenue/movements/activities',
  'GET /api/v1/revenue/movements/largest',
  'GET /api/v1/revenue/movements',
  'GET /api/v1/revenue/mrr-overrides',
  'GET /api/v1/revenue/mrr',
  'GET /api/v1/revenue/price-overrides',
  'GET /api/v1/revenue/seat-settings/{source}',
  'PATCH /api/v1/revenue/seat-settings/{source}',
  'POST /api/v1/revenue/sources/{key}:backfill',
  'POST /api/v1/revenue/sources/{key}:pause',
  'POST /api/v1/revenue/sources/{key}:pull',
  'POST /api/v1/revenue/sources/{key}:replay',
  'POST /api/v1/revenue/sources/{key}:resume',
  'GET /api/v1/revenue/sources',
  'POST /api/v1/revenue/sources',
  'GET /api/v1/revenue/status',
  'GET /api/v1/revenue/summary',
]);

/** The slug the request being started was built for (set around `fetch`, see `pin`). */
let pinned: { slug: string | undefined } | undefined;

type Fetch<R> = (signal: AbortSignal) => R;

/** Runs `fetch` with the slug the options were built for, so `moduleRequest` sends that one. */
function pin<R>(slug: string | undefined, fetch: Fetch<R>): Fetch<R> {
  return (signal) => {
    const outer = pinned;
    pinned = { slug };
    try {
      return fetch(signal);
    } finally {
      pinned = outer;
    }
  };
}

/** `params` with the slug added (a plain object, or nothing); unchanged when there is no slug. */
function withSlug(params: unknown, slug: string | undefined): unknown {
  if (slug === undefined) return params;
  if (params === undefined || params === null) return { project: slug };
  if (typeof params === 'object' && !Array.isArray(params)) return { ...params, project: slug };
  return { params, project: slug };
}

type AuxArgs<T> = Parameters<typeof sdkAuxQueryOptions<T>>[0];
type ListArgs<T> = Parameters<typeof sdkListQueryOptions<T>>[0];

/** The SDK's `auxQueryOptions`, with the current project in the key and the request. */
export function auxQueryOptions<T>(args: AuxArgs<T>) {
  const slug = currentProjectSlug();
  return sdkAuxQueryOptions<T>({
    ...args,
    params: withSlug(args.params, slug),
    fetch: pin(slug, args.fetch),
  });
}

/** The SDK's `listQueryOptions`, with the current project in the key and the request. */
export function listQueryOptions<T>(args: ListArgs<T>) {
  const slug = currentProjectSlug();
  return sdkListQueryOptions<T>({
    ...args,
    params: withSlug(args.params, slug),
    fetch: pin(slug, args.fetch),
  });
}

/** The SDK's `moduleRequest`, adding `project` to the calls that take it while isolation is on. */
export function moduleRequest<T>(
  method: HttpMethod,
  path: PlatformPath,
  options: RequestOptions = {},
) {
  const slug = pinned === undefined ? currentProjectSlug() : pinned.slug;
  if (slug === undefined || !TAKES_PROJECT.has(`${method} ${path}`)) {
    return sdkModuleRequest<T>(method, path, options);
  }
  return sdkModuleRequest<T>(method, path, {
    ...options,
    query: { ...options.query, project: slug },
  });
}
