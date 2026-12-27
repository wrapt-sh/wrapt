import type { Paths } from '@wrapt/api-client/client';
import { ApiError, newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { auxQueryOptions } from '@/data/bound-queries';
import { createGrant } from '../admin/grants/grants';
import { connect, problemReason, type Connection } from '../integrations/api';
import { reasonMessage } from '../integrations/format';
import { bindResource, hasProblem } from '../projects/admin/requests';
import { currentProjectSlug } from '../projects/selectors';
import { getProjectsState } from '../projects/store';
import type { ProjectResourceList } from '../projects/api';

/** The Stripe side of a setup (PRD-15 section 5.5), shared by the CRM and Revenue. */

type Json<T> = T extends { content: { 'application/json': infer B } } ? B : never;

export type StripeState = Json<Paths['/api/v1/revenue/catalog']['get']['responses'][200]>;
type StripeSources = Json<Paths['/api/v1/revenue/sources']['get']['responses'][200]>;

/** The project a read names: the current one while projects are on, else the server's only one. */
const projectParam = () => {
  const project = currentProjectSlug();
  return project === undefined ? {} : { query: { project } };
};

/** Whether this server can read Stripe prices, and the project's connected accounts. */
export const stripeStateQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<StripeState>({
    module: 'revenue',
    name: 'stripe-state',
    params: { project: currentProjectSlug() ?? '' },
    fetch: (signal) =>
      api.request<StripeState>('GET', '/api/v1/revenue/catalog', { signal, ...projectParam() }),
  }),
  retry: false,
});

/**
 * The accounts that are connected already, in every project; what an administrator without access
 * to revenue is refused (`isAccessMissing`).
 */
export const stripeSourcesQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<StripeSources>({
    module: 'revenue',
    name: 'stripe-sources',
    fetch: (signal) =>
      api.request<StripeSources>('GET', '/api/v1/revenue/sources', {
        signal,
        ...(currentProjectSlug() === undefined ? {} : { query: { project: 'all' } }),
      }),
  }),
  retry: false,
});

/** Stripe holds revenue figures, so connecting it needs the grant for them (ADR-0009). */
export const isAccessMissing = (error: unknown): boolean =>
  problemReason(error) === 'data_class_required';

/** Gives the person access to revenue; having it already is fine. */
export async function grantRevenue(api: PlatformApi, userId: string): Promise<void> {
  try {
    await createGrant(
      api,
      { user_id: userId, data_class: 'revenue', reason: 'Connects Stripe to this workspace' },
      newIdempotencyKey(),
    );
  } catch (error) {
    if (!(error instanceof ApiError && error.kind === 'conflict')) throw error;
  }
}

/** The account is used by another project; `project` names it when the person can see it. */
export class StripeInUseError extends Error {
  constructor(readonly project: string | undefined) {
    super('The Stripe account belongs to another project');
  }
}

/** The name of the project that uses `account`, among those of the person. */
async function projectUsing(api: PlatformApi, account: string): Promise<string | undefined> {
  const found = await Promise.all(
    getProjectsState().projects.map(async (project) => {
      try {
        const list = unwrap(
          await api.request<ProjectResourceList>('GET', '/api/v1/projects/{slug}/resources', {
            pathParams: { slug: project.slug },
            query: { kind: 'stripe_account' },
          }),
        );
        return list.items.some((r) => r.external_id === account) ? project.name : undefined;
      } catch {
        return undefined;
      }
    }),
  );
  return found.find((name) => name !== undefined);
}

export interface StripeKey {
  accountId: string;
  key: string;
  /** What people call the account. */
  label: string;
  /** The currency of the reports, the project's. */
  currency: string | null | undefined;
}

/** Saves the key as the workspace's Stripe connection, as Admin > Integrations does. */
export async function connectKey(api: PlatformApi, input: StripeKey): Promise<Connection> {
  const result = await connect(
    api,
    {
      provider: 'stripe',
      scope_kind: 'org',
      config: {
        account_id: input.accountId,
        label: input.label,
        ...(input.currency ? { currency: input.currency.toLowerCase() } : {}),
      },
      secrets: { api_key: input.key },
    },
    newIdempotencyKey(),
  );
  if (result.kind !== 'connection') throw new Error('Stripe does not connect through sign-in');
  return result.connection;
}

/**
 * Uses a connection in `project`: binds its account to the project, then makes it a source of
 * Revenue, which starts the import. Both may be repeated, so a run that broke off goes on here.
 */
export async function adoptStripeAccount(
  api: PlatformApi,
  project: string,
  connection: Pick<Connection, 'id' | 'external_account_id' | 'display_name'>,
): Promise<void> {
  const account = connection.external_account_id;
  try {
    await bindResource(api, project, {
      kind: 'stripe_account',
      external_id: account,
      connection_id: connection.id,
      label: connection.display_name,
    });
  } catch (error) {
    if (hasProblem(error, 'project.resource_in_use')) {
      throw new StripeInUseError(await projectUsing(api, account));
    }
    if (!hasProblem(error, 'projects.resource_exists')) throw error;
  }
  unwrap(
    await api.request('POST', '/api/v1/revenue/sources', {
      body: { connection_id: connection.id, project },
      idempotencyKey: newIdempotencyKey(),
    }),
  );
}

/** Why connecting failed, in one sentence. */
export function stripeProblem(error: unknown, fallback: string): string {
  if (error instanceof StripeInUseError) {
    return error.project === undefined
      ? 'Another project uses this Stripe account. An account belongs to one project.'
      : `${error.project} uses this Stripe account. An account belongs to one project.`;
  }
  const reason = problemReason(error);
  if (reason === 'provider_rejected') {
    // The connector's own refusal of a live key (`[integrations.stripe] allow_live`).
    return error instanceof ApiError && error.problem?.detail?.includes('live-mode') === true
      ? 'This server accepts test keys only.'
      : 'Stripe refused this key. Check that it is complete and may read customers.';
  }
  return reasonMessage(reason, 'Stripe', fallback);
}

/** What is wrong with the two fields, before anything is sent. */
export function checkStripeKey(input: { accountId: string; key: string }): {
  accountId?: string;
  key?: string;
} {
  const account = input.accountId.trim();
  const key = input.key.trim();
  return {
    ...(/^acct_[A-Za-z0-9]{1,60}$/.test(account)
      ? {}
      : { accountId: 'An account ID starts with acct_.' }),
    ...(/^[rs]k_(live|test)_/.test(key)
      ? {}
      : {
          key: key.startsWith('pk_')
            ? 'This is a publishable key. Create a secret key instead.'
            : 'A key starts with rk_live_ or rk_test_.',
        }),
  };
}
