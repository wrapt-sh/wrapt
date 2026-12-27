import { z } from 'zod';
import { COMPANY_VIEWS } from './types';

/**
 * The URL state of the CRM routes (CC4b S1, ADR-0026). Every field is `.catch()`-safe; `peek` and
 * the other shell keys belong to the root route.
 *
 * - `owner`: the Owner select, a user id, or `@me`; absent means Everyone. It narrows the board
 *   and the lists as `owner:<user id>` in the text DSL (`filterText`).
 * - `q`: the text and DSL filter of the board and the lists.
 * - `view`: the Companies list views (Relevant, All, Hidden, Customers).
 * - `sort`: the Companies and Contacts list order, `-` for descending.
 * - `new`: opens the New company dialog; `stage` preselects its stage ("+ Add" in a column).
 */
export const crmSearchSchema = z.object({
  owner: z.string().optional().catch(undefined),
  q: z.string().optional().catch(undefined),
  view: z.enum(COMPANY_VIEWS).optional().catch(undefined),
  sort: z.string().optional().catch(undefined),
  new: z
    .union([z.literal(1), z.literal('1'), z.literal(true), z.literal('true')])
    .transform(() => 1 as const)
    .optional()
    .catch(undefined),
  stage: z.string().optional().catch(undefined),
});

export type CrmSearch = z.infer<typeof crmSearchSchema>;

/**
 * The search of a detail route: `ctx` is the id of the list snapshot the page was opened from (the
 * pipeline or the Companies list), for "n / total", previous and next (shell `list-context`).
 */
export const detailSearchSchema = z.object({
  ctx: z.string().optional().catch(undefined),
});

/** The DSL text the owner select and the text filter stand for, or `undefined` when there is none. */
export function filterText(search: Pick<CrmSearch, 'owner' | 'q'>): string | undefined {
  const parts = [search.owner ? `owner:${search.owner}` : '', search.q?.trim() ?? ''].filter(
    (part) => part !== '',
  );
  return parts.length === 0 ? undefined : parts.join(' ');
}
