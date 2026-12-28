import type { Paths } from '@wrapt/api-client/client';
import { ApiError, newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { auxQueryOptions, invalidateQueries } from '@/data/bound-queries';
import { guardedMutationFn } from '@/data/write-guard';
import { problemReason } from '../integrations/api';
import { currentProjectSlug } from '../projects/selectors';
import { cookieDomainOf, freeName, slugOf } from './address';

/**
 * The site of Web analytics and the app of Product analytics are both a property of the server
 * (`/analytics/properties`), so their setups share these requests. Administrators only.
 */

type Json<T> = T extends { content: { 'application/json': infer B } } ? B : never;
type Properties = Paths['/api/v1/analytics/properties'];
type Property = Paths['/api/v1/analytics/properties/{slug}'];

export type SetupProperty = Json<Properties['get']['responses'][200]>['items'][number];
type CreateBody = NonNullable<Properties['post']['requestBody']>['content']['application/json'];
type UpdateBody = NonNullable<Property['patch']['requestBody']>['content']['application/json'];
type Created = Json<Properties['post']['responses'][201]>;
type PolicyPath = Paths['/api/v1/analytics/properties/{slug}/consent-policies'];
export type PolicyBody = NonNullable<
  PolicyPath['post']['requestBody']
>['content']['application/json'];
type NewKey = Json<
  Paths['/api/v1/analytics/properties/{slug}/write-keys']['post']['responses'][201]
>;

const LIST = '/api/v1/analytics/properties' as const;
const ONE = '/api/v1/analytics/properties/{slug}' as const;

/** Every property the person reaches, also those of other projects: an address is used once. */
export const setupPropertiesQuery = (api: PlatformApi) => {
  const project = currentProjectSlug();
  return {
    ...auxQueryOptions<{ items: SetupProperty[] }>({
      module: 'shell',
      name: 'setup-properties',
      params: { project: project ?? '' },
      fetch: (signal) =>
        api.request<{ items: SetupProperty[] }>('GET', LIST, {
          signal,
          ...(project === undefined ? {} : { query: { project: 'all' } }),
        }),
    }),
    retry: false,
  };
};

/** Whether the property is one of `project`; a server without project isolation names none. */
export const isOfProject = (property: SetupProperty, project: string): boolean =>
  property.project == null || property.project.slug === project;

/** The modules keep their own copies of the list. */
const LISTS: ReadonlySet<unknown> = new Set(['properties', 'admin-properties', 'setup-properties']);

const refresh = () =>
  invalidateQueries({
    predicate: ({ queryKey }) => queryKey[1] === 'aux' && LISTS.has(queryKey[2]),
  });

async function write<T>(send: () => Promise<Parameters<typeof unwrap<T>>[0]>): Promise<T> {
  try {
    return unwrap(await guardedMutationFn(send)(undefined));
  } finally {
    // Also after a failure: somebody else may have changed what is shown.
    await refresh();
  }
}

/** The address belongs to another site or app. */
export class AddressInUseError extends Error {
  constructor(
    readonly host: string,
    readonly owner: SetupProperty,
  ) {
    super('The address belongs to another property');
  }
}

function checkHost(host: string, all: readonly SetupProperty[], own?: SetupProperty): void {
  const owner = all.find((p) => p.slug !== own?.slug && p.hosts.some((h) => h.host === host));
  if (owner !== undefined) throw new AddressInUseError(host, owner);
}

export interface NewProperty {
  kind: 'web' | 'app';
  host: string;
  name: string;
  timezone?: string;
  /** Whose people it shares; its own when absent. */
  with?: SetupProperty | undefined;
}

/** Whether anybody is asked before they are measured, so the tracker waits for `CONSENT_CALL`. */
export const asksFirst = ({
  default_mode,
  modes,
}: Pick<SetupProperty['consent_policy'], 'default_mode' | 'modes'>): boolean =>
  [default_mode, ...Object.values(modes)].includes('consent_required');

const covers = (domain: string, host: string) => host === domain || host.endsWith(`.${domain}`);

/** Creates a site or an app at its address, under a slug nobody has. */
export async function createProperty(
  api: PlatformApi,
  all: readonly SetupProperty[],
  { kind, host, name, timezone, with: shared }: NewProperty,
): Promise<Created> {
  checkHost(host, all);
  const domain =
    shared === undefined ? cookieDomainOf(host) : await sharedCookieDomain(api, shared, host);
  // The slug also names the people a property counts, so it avoids both kinds of names.
  const slug = freeName(slugOf(host), new Set(all.flatMap((p) => [p.slug, p.namespace])));
  const project = currentProjectSlug();
  const body: CreateBody = {
    slug,
    name,
    kind,
    ...(shared === undefined ? {} : { namespace: shared.namespace }),
    ...(timezone === undefined ? {} : { timezone }),
    ...(domain === null ? {} : { cookie_domain: domain }),
    hosts: [{ host, environment: 'production' }],
  };
  return write<Created>(() =>
    api.request<Created>('POST', LIST, {
      body,
      idempotencyKey: newIdempotencyKey(),
      ...(project === undefined ? {} : { query: { project } }),
    }),
  );
}

/**
 * The domain of the cookie of an app whose users are a site's visitors: the site's own, so both see
 * the same visitor (ADR-0062). A site that keeps its cookie to itself shares it from now on. An app
 * at an address of its own cannot read it.
 */
async function sharedCookieDomain(
  api: PlatformApi,
  site: SetupProperty,
  host: string,
): Promise<string | null> {
  const main = mainHostOf(site);
  const domain =
    site.cookie_domain?.replace(/^\./, '') ?? (main === undefined ? null : cookieDomainOf(main));
  if (domain === null || !covers(domain, host)) return cookieDomainOf(host);
  if (site.cookie_domain == null) await patchProperty(api, site, { cookie_domain: domain });
  return domain;
}

/** The host people know a property by: its first production one. */
export const mainHostOf = (property: SetupProperty): string | undefined =>
  (
    property.hosts.find((h) => (h.environment ?? 'production') === 'production') ??
    property.hosts[0]
  )?.host;

const patchProperty = (api: PlatformApi, property: SetupProperty, body: UpdateBody) =>
  write<SetupProperty>(() =>
    api.request<SetupProperty>('PATCH', ONE, {
      pathParams: { slug: property.slug },
      body,
      ifMatch: `"${String(property.version)}"`,
      idempotencyKey: newIdempotencyKey(),
    }),
  );

/** Saves changed answers; an unchanged one is not written. Its other hosts stay. */
export async function changeProperty(
  api: PlatformApi,
  all: readonly SetupProperty[],
  property: SetupProperty,
  { host, name, timezone }: Pick<NewProperty, 'host' | 'name' | 'timezone'>,
): Promise<void> {
  const before = mainHostOf(property);
  const patch: UpdateBody = {};
  if (name !== property.name) patch.name = name;
  if (timezone !== undefined && timezone !== property.timezone) patch.timezone = timezone;
  if (host !== before) {
    checkHost(host, all, property);
    patch.hosts = [
      { host, environment: 'production' },
      ...property.hosts.filter((h) => h.host !== before && h.host !== host),
    ];
    // A domain that somebody chose stays while a browser accepts it from the new address.
    const domain = property.cookie_domain ?? null;
    const followed = before !== undefined && domain === cookieDomainOf(before);
    if (followed || (domain !== null && !covers(domain.replace(/^\./, ''), host)))
      patch.cookie_domain = cookieDomainOf(host);
  }
  if (Object.keys(patch).length > 0) await patchProperty(api, property, patch);
}

/** Saves the next version of the rules when people are measured. */
export async function savePolicy(
  api: PlatformApi,
  property: SetupProperty,
  body: PolicyBody,
): Promise<void> {
  await write<unknown>(() =>
    api.request('POST', `${ONE}/consent-policies`, {
      pathParams: { slug: property.slug },
      body,
      idempotencyKey: newIdempotencyKey(),
    }),
  );
}

/** A new key for a server; its secret is in this answer only. */
export async function createServerKey(api: PlatformApi, property: SetupProperty): Promise<string> {
  const made = await write<NewKey>(() =>
    api.request<NewKey>('POST', `${ONE}/write-keys`, {
      pathParams: { slug: property.slug },
      body: { label: 'setup' },
      idempotencyKey: newIdempotencyKey(),
    }),
  );
  return made.secret;
}

/** Why an answer was not saved, in words; undefined for the general sentence. */
export function propertyProblem(error: unknown): string | undefined {
  if (error instanceof AddressInUseError)
    return `${error.host} belongs to ${error.owner.name} already. An address can only be used once.`;
  if (!(error instanceof ApiError)) return undefined;
  if (error.kind === 'version_conflict')
    return 'Somebody else changed it a moment ago. Check the answers and continue.';
  if (error.kind === 'validation')
    return error.problem?.errors?.map((e) => e.message ?? e.code).join(' ') || undefined;
  switch (problemReason(error)) {
    case 'conflict':
    case 'slug_in_use':
      return 'The address is used already, maybe in a project that you cannot see.';
    default:
      return undefined;
  }
}
