import { z } from 'zod';

/**
 * The URL state of the `/product` routes (DT6a D11, ADR-0026): the tabs are path segments, so
 * these are view options only. Every field is `.catch()`-safe and the defaults (the first
 * dashboard, its first metric, 12 weeks, the metric's own grain, no segment, split or compare)
 * are applied by the screens, so the URL stays short.
 */
export const productSearchSchema = z.object({
  dashboard: z.string().min(1).optional().catch(undefined),
  metric: z.string().min(1).optional().catch(undefined),
  // 12 weeks is the default, so it never stays in the URL.
  range: z
    .union([z.literal(4), z.literal(12), z.literal(26), z.literal(52)])
    .optional()
    .catch(undefined)
    .transform((v) => (v === 12 ? undefined : v)),
  grain: z.enum(['day', 'week', 'month']).optional().catch(undefined),
  segment: z.string().min(1).optional().catch(undefined),
  compare: z.enum(['previous_period', 'previous_year']).optional().catch(undefined),
  split: z.string().min(1).optional().catch(undefined),
  // Metrics filters (PA-FR-26): `field:op:value` texts, see `filters.ts`; none is the default.
  filter: z
    .array(z.string().min(1))
    .max(5)
    .optional()
    .catch(undefined)
    .transform((v) => (v && v.length > 0 ? v : undefined)),
  insight: z.string().min(1).optional().catch(undefined),
  // Funnels: the step whose drop-off list is open (1 to 9, DropoffRequest.step).
  dropoff: z.coerce.number().int().min(1).max(9).optional().catch(undefined),
  // Explore: the series rows (`A|event|measure|property`, see `explore.ts`) and the formula, so a
  // query is a link. Without them the first seen event, or the opened insight, is the start.
  series: z.array(z.string().min(1)).max(6).optional().catch(undefined),
  formula: z.string().min(1).max(200).optional().catch(undefined),
  annotation: z.string().min(1).optional().catch(undefined),
  // Changes tab filters: no kind and no namespace are the defaults and stay out of the URL.
  kind: z
    .enum(['release', 'experiment', 'flag', 'campaign', 'incident', 'data'])
    .optional()
    .catch(undefined),
  namespace: z.string().min(1).optional().catch(undefined),
  // Catalog filters: no text and no filter are the defaults and stay out of the URL.
  q: z.string().min(1).optional().catch(undefined),
  status: z.enum(['draft', 'certified', 'deprecated']).optional().catch(undefined),
  source: z.enum(['product', 'web', 'revenue']).optional().catch(undefined),
  tag: z.string().min(1).optional().catch(undefined),
  // Workspaces: the account drawer (`<namespace>/<account id>`) and a user's timeline (PA-FR-51).
  account: z.string().min(1).optional().catch(undefined),
  user: z.string().min(1).optional().catch(undefined),
  // The name the timeline's title shows (the link that opens it knows it; ids are never shown).
  uname: z.string().min(1).optional().catch(undefined),
  // Catalog: the event definition drawer, by `<namespace>/<name>` or by the registry's id (the
  // graph route `/product/events?definition={id}`).
  event: z.string().min(1).optional().catch(undefined),
  definition: z.string().min(1).optional().catch(undefined),
  // Explore: the trend is the default and never stays in the URL.
  mode: z
    .enum(['trend', 'breakdown'])
    .optional()
    .catch(undefined)
    .transform((v) => (v === 'trend' ? undefined : v)),
  // The heatmap is the default and never stays in the URL.
  view: z
    .enum(['heatmap', 'curve'])
    .optional()
    .catch(undefined)
    .transform((v) => (v === 'heatmap' ? undefined : v)),
});

export type ProductSearch = z.infer<typeof productSearchSchema>;
