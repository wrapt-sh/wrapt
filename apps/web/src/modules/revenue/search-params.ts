import { z } from 'zod';
import { TABS } from './types';

/**
 * The URL state of `/revenue` (DT7c-b S1, D21, ADR-0026): `tab` (absent means Overview), `source`
 * (a source key or `all`; absent means the only source, or `all`) and `cohort` (the Cohorts tab's mode, `revenue` by default) `q` (the customer search,
 * `/` focuses it), `plan` (the Customers plan filter) and `segment` (a saved segment's id, applied to
 * the customer and movement lists). Every field is `.catch()`-safe; `peek` and the other shell keys belong to the
 * root route (`?peek=stripe:<source>:<cus>` opens the customer drawer). Later groups add the
 * filters of their tabs here.
 */
export const revenueSearchSchema = z.object({
  tab: z.enum(TABS).optional().catch(undefined),
  source: z.string().max(64).optional().catch(undefined),
  cohort: z.enum(['revenue', 'logo']).optional().catch(undefined),
  q: z.string().max(200).optional().catch(undefined),
  plan: z.string().max(100).optional().catch(undefined),
  segment: z.string().max(64).optional().catch(undefined),
});

export type RevenueSearch = z.infer<typeof revenueSearchSchema>;

/** The search of a settings or customer route: the source only. */
export const sourceSearchSchema = z.object({
  source: z.string().max(64).optional().catch(undefined),
});
