import { z } from 'zod';

const day = z.string().regex(/^\d{4}-\d{2}-\d{2}$/);

/**
 * The URL state of `/web` (DT5a D10, DT5b B5, ADR-0026): `tab`, the Overview `range` (7, 30 or 90
 * days, or `custom` with `from` and `to`), `compare` (`none` turns the previous period off), the
 * repeated `filter` items (`field:op:value`) and the `property` slug. Every field is
 * `.catch()`-safe; the defaults (Overview, 30 days, previous period, the first web property by
 * name) are applied by the screen, so the URL stays short and a link reproduces the view.
 */
export const webSearchSchema = z.object({
  tab: z.enum(['overview', 'companies', 'events']).optional().catch(undefined),
  range: z
    .union([z.literal(7), z.literal(30), z.literal(90), z.literal('custom')])
    .optional()
    .catch(undefined),
  from: day.optional().catch(undefined),
  to: day.optional().catch(undefined),
  compare: z.literal('none').optional().catch(undefined),
  filter: z.array(z.string().max(300)).max(10).optional().catch(undefined),
  property: z.string().optional().catch(undefined),
  /** Companies tab: `identified` (signup) or `account` only. */
  identified: z.enum(['identified', 'account']).optional().catch(undefined),
  /** Companies tab: `in` the CRM or `out` of it. */
  crm: z.enum(['in', 'out']).optional().catch(undefined),
  /** The open company drawer: a CRM key (`C-3`) or a domain. */
  company: z.string().max(253).optional().catch(undefined),
  /** The visitor view in the company drawer: a person id. */
  visitor: z.string().max(64).optional().catch(undefined),
});

export type WebSearch = z.infer<typeof webSearchSchema>;
