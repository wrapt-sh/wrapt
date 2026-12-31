import { formatRef, parseRef } from '@wrapt/api-client/refs';
import { z } from 'zod';
import { classLabels, severityLabels } from '@/shell/inbox/labels';

/**
 * A search param that holds a ref (`peek`, `item`, `loop`): valid when `parseRef` accepts it,
 * and canonicalised (`t-205` reads as `T-205`). A bad value is dropped, never thrown.
 */
export const refParam = z
  .string()
  .refine((s) => parseRef(s).ok)
  .transform((s) => {
    const parsed = parseRef(s);
    return parsed.ok ? formatRef(parsed.value) : s;
  })
  .optional()
  .catch(undefined);

/** `setup=1` opens a module's setup again from its settings (PRD-15 section 5.5). */
export const setupParam = z
  .preprocess(
    (value) => (value === 1 || value === '1' || value === true ? 1 : undefined),
    z.literal(1).optional(),
  )
  .catch(undefined);

/** Inbox links can address either an item UUID or a shell ref such as PC-88. */
export const inboxItemParam = z.union([z.uuid(), refParam.unwrap()]).optional().catch(undefined);

export const booleanParam = z.preprocess(
  (value) =>
    value === '1' || value === 1 || value === 'true'
      ? true
      : value === '0' || value === 0 || value === 'false'
        ? false
        : value,
  z.boolean().optional().catch(undefined),
);

export function commaListParam(values: readonly string[] | ((value: string) => boolean)) {
  const isValue = typeof values === 'function' ? values : (value: string) => values.includes(value);
  return z
    .string()
    .transform((text) => [...new Set(text.split(',').filter(isValue))].join(',') || undefined)
    .optional()
    .catch(undefined);
}

export const INBOX_TABS = ['all', 'needs_action', 'mentions', 'review', 'done', 'snoozed'] as const;
export type InboxTab = (typeof INBOX_TABS)[number];

const MODULE_ID = /^[a-z][a-z0-9_-]*$/;
/** The modules the filter offers first; the modules of other plugins follow (`inboxModules`). */
export const INBOX_MODULES = [
  'shell',
  'comments',
  'review',
  'metering',
  'tasks',
  'notes',
  'boards',
  'meetings',
  'threads',
  'loops',
  'web',
  'product',
  'ab',
  'revenue',
  'crm',
  'campaigns',
] as const;
/** Item UUID/ref, stable group identity, URL filters and the selected saved view. */
export const inboxSearchSchema = z.object({
  item: inboxItemParam,
  group: z.string().min(1).optional().catch(undefined),
  unread: booleanParam.transform((value) => value || undefined),
  class: commaListParam(Object.keys(classLabels)),
  severity: commaListParam(Object.keys(severityLabels)),
  // Any module id: which ones there are depends on the installed plugins.
  module: commaListParam((id) => MODULE_ID.test(id)),
  view: z.uuid().optional().catch(undefined),
  loop: refParam,
  scope: z.enum(['all']).optional().catch(undefined),
  state: z
    .enum([
      'any',
      'pending',
      'approved',
      'applied',
      'failed',
      'rejected',
      'expired',
      'withdrawn',
      'auto_applied',
      'reverted',
    ])
    .optional()
    .catch(undefined)
    .transform((value) => (value === 'pending' ? undefined : value)),
  kind: z
    .string()
    .regex(/^[a-z][a-z0-9_]*\.[a-z][a-z0-9_]*$/)
    .optional()
    .catch(undefined),
  target: refParam,
  source: z
    .union([z.literal('user'), refParam.unwrap()])
    .optional()
    .catch(undefined),
});
export type InboxSearch = z.infer<typeof inboxSearchSchema>;

/** The OAuth return (`/settings/connections` and `/admin/integrations`): read once, then removed. */
export const oauthReturnSearch = {
  oauth: z.enum(['connected', 'failed']).optional().catch(undefined),
  /** Whether the Google return also granted sending email (ADR-0110): `enabled` or `declined`. */
  email: z.enum(['enabled', 'declined']).optional().catch(undefined),
  reason: z.string().max(64).optional().catch(undefined),
  provider: z.string().max(64).optional().catch(undefined),
  connection: z.uuid().optional().catch(undefined),
};

export const AUDIT_CATEGORIES = [
  'security',
  'domain_write',
  'sensitive_read',
  'agent_call',
] as const;
const adminText = z.string().trim().min(1).max(512).optional().catch(undefined);
const adminInstant = z.iso.datetime({ offset: true }).optional().catch(undefined);

/** Shared by Audit and System; a section switch preserves shareable filters and drawers. */
export const adminSearchSchema = z.object({
  ...oauthReturnSearch,
  category: z.preprocess(
    (value) => (typeof value === 'string' ? value.split(',') : value),
    z
      .array(z.enum(AUDIT_CATEGORIES))
      .transform((values) => [...new Set(values)])
      .optional()
      .catch(undefined),
  ),
  actor: z.uuid().optional().catch(undefined),
  actor_type: z.enum(['user', 'agent', 'integration', 'system']).optional().catch(undefined),
  agent: adminText,
  subject: adminText,
  action: adminText,
  outcome: z.enum(['success', 'denied', 'failed']).optional().catch(undefined),
  range: z.enum(['1h', '24h', '7d', '30d', 'custom']).optional().catch(undefined),
  from: adminInstant,
  to: adminInstant,
  entry: z.uuid().optional().catch(undefined),
  tab: z.enum(['settings', 'events', 'jobs', 'search']).optional().catch(undefined),
  setting: adminText,
  job: adminText,
  workflow: adminText,
  dl_consumer: adminText,
  dl_state: adminText,
  job_queue: adminText,
  job_state: adminText,
  job_kind: adminText,
  /** The property a module's admin section shows (Web analytics, `?property=<slug>`). */
  property: adminText,
  /** `?accept=1` opens a module section's acceptance prompt (Threads' Account pool, D16.3). */
  // The URL parser reads `1` as a number; a typed link may send either.
  accept: z
    .union([z.literal(1), z.literal('1')])
    .optional()
    .catch(undefined),
});
export type AdminSearch = z.infer<typeof adminSearchSchema>;
