import type { AdminGrant, DataClass } from '@wrapt/api-client/platform';
import { unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { FIRST_PARTY_PLUGINS } from '@/shell/plugins/first-party.gen';
import { usePluginCheck } from '@/shell/plugins/use-plugin-enabled';

/**
 * The built-in data classes in the server's order, with the words Admin > Grants shows (mockup
 * `AG_CLASSES`). The shell keeps its own list: it must not import a module's files.
 */
export const GRANT_CLASSES: readonly { id: DataClass; label: string; description: string }[] = [
  {
    id: 'revenue',
    label: 'Revenue',
    description: 'MRR, customers and invoices in Revenue, and Stripe prices in CRM pricing.',
  },
  {
    id: 'crm.pii',
    label: 'CRM personal data',
    description: 'Emails, phone numbers and profiles of people in the CRM.',
  },
  {
    id: 'recordings.private',
    label: 'Private recordings',
    description: 'Recordings and transcripts of private calls.',
  },
  {
    id: 'analytics.pii',
    label: 'Analytics personal data',
    description: 'Personal data in Web and Product analytics.',
  },
  {
    id: 'secrets',
    label: 'Secrets',
    description: 'Stored secrets and credentials. Agents never get this class.',
  },
];

export type GrantClass = (typeof GRANT_CLASSES)[number];

/**
 * The classes the screen shows. A build without plugins leaves out a class of data that only
 * missing plugins keep, unless somebody still holds a grant of it.
 */
export function useGrantClasses(grants: readonly AdminGrant[]): readonly GrantClass[] {
  const isOn = usePluginCheck();
  if (!__WRAPT_CORE__) return GRANT_CLASSES;
  return GRANT_CLASSES.filter(({ id }) => {
    const owners = FIRST_PARTY_PLUGINS.filter((plugin) => plugin.dataClasses.includes(id));
    return (
      owners.length === 0 ||
      owners.some((plugin) => isOn(plugin.id)) ||
      grants.some((grant) => grant.data_class === id)
    );
  });
}

/** The active grant of one person and class, if any. */
export function findGrant(
  grants: readonly AdminGrant[],
  userId: string,
  dataClass: DataClass,
): AdminGrant | undefined {
  return grants.find((g) => g.user_id === userId && g.data_class === dataClass);
}

/** `POST /api/v1/admin/grants`: grants one class to one person (needs a recent sign-in). */
export async function createGrant(
  api: PlatformApi,
  body: { user_id: string; data_class: DataClass; reason: string },
  idempotencyKey: string,
): Promise<AdminGrant> {
  return unwrap(
    await api.request<AdminGrant>('POST', '/api/v1/admin/grants', { body, idempotencyKey }),
  );
}

/** `PATCH /api/v1/admin/grants/{id}` with `{revoked: true}`: the revoked grant. */
export async function revokeGrant(
  api: PlatformApi,
  id: string,
  idempotencyKey: string,
): Promise<AdminGrant> {
  return unwrap(
    await api.request<AdminGrant>('PATCH', '/api/v1/admin/grants/{id}', {
      body: { revoked: true },
      pathParams: { id },
      idempotencyKey,
    }),
  );
}
