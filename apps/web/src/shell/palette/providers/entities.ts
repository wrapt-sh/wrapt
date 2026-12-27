import type { SearchProvider, SearchResponse } from '../../search/types';
import type { EntityGroupInput } from '../model';
import { kindLabel, orderKinds } from '../model';
import type { PaletteItem } from '../types';

/** ADR-0011: at most 5 per group. */
export const ENTITY_LIMIT = 5;
/** Entities are searched from two characters. */
export const ENTITY_MIN_CHARS = 2;
/**
 * Debounce of the full-text lookup: 200 ms after typing stops (ADR-0011). Exact keys skip it.
 */
export const ENTITY_DEBOUNCE_MS = 200;

export function searchEntities(
  search: SearchProvider,
  query: string,
  signal: AbortSignal,
  kinds?: readonly string[],
  project?: string,
): Promise<SearchResponse> {
  return search.search(query.trim(), {
    limit: ENTITY_LIMIT,
    signal,
    ...(kinds ? { kinds } : {}),
    ...(project ? { project } : {}),
  });
}

/** The entity groups in the fixed kind order; `modules` lists each visible module's kinds in menu order. */
export function entityGroups(
  response: SearchResponse,
  modules: readonly { kinds: readonly string[] }[],
  /** Kinds of the modules the viewer can see; any other group is dropped. */
  allowedKinds?: readonly string[],
): EntityGroupInput[] {
  const present = response.groups.filter(
    (g) => g.items.length > 0 && (!allowedKinds || allowedKinds.includes(g.kind)),
  );
  const order = orderKinds(
    modules,
    present.map((g) => g.kind),
  );
  return order.flatMap((kind) => {
    const group = present.find((g) => g.kind === kind);
    if (!group) return [];
    const items: PaletteItem[] = group.items.slice(0, ENTITY_LIMIT).map((item) => ({
      id: `ent:${item.ref}`,
      kind: 'entity',
      title: item.title,
      ...(item.subtitle ? { subtitle: item.subtitle } : {}),
      ...(item.highlights.title.length > 0 ? { highlights: item.highlights.title } : {}),
      ref: item.ref,
      search: item,
      ...(item.project_id ? { projectId: item.project_id } : {}),
    }));
    return [{ kind, label: kindLabel(kind), items }];
  });
}
