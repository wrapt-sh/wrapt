import type { Query } from '@tanstack/react-query';
import { invalidateQueries } from '@/shell/sdk';

/*
 * Precise invalidation for the Web module (ADR-0021 §5a). Each write names the key families it can
 * change, as an allow-list; the reports (`overview`, `live`, `annotations`) and the other families
 * keep their `staleTime`. Only the "Reload" dialogs refresh the whole module (`invalidateWeb`).
 */

const inModule = (q: Query): boolean => q.queryKey[0] === 'web';

const auxNamed =
  (...names: string[]) =>
  (q: Query): boolean =>
    inModule(q) && q.queryKey[1] === 'aux' && names.includes(String(q.queryKey[2]));

const refresh = (...names: string[]): Promise<void> =>
  invalidateQueries({ predicate: auxNamed(...names) });

/** Every web read again: for the "Reload" dialogs, and the fallback of an unknown admin write. */
export const invalidateWeb = (): Promise<void> => invalidateQueries({ predicate: inModule });

/**
 * A virtual event was created, edited or archived: it shows in the Events tab, and a change to its
 * matching rules raises the version of the goals linked to it (the goal dialog sends it in If-Match).
 */
export const invalidateWebVirtualEvents = (): Promise<void> =>
  refresh('virtual-events', 'events-tab', 'goals');

/** A goal was created, edited or archived (the Events tab lists goals with their metrics). */
export const invalidateWebGoals = (): Promise<void> => refresh('goals', 'events-tab');

/** The property admin: properties, keys, consent policy (the property list shows their state). */
export const invalidateWebAdminProperties = (): Promise<void> =>
  refresh('admin-properties', 'properties');

/** A new channel rule version was saved. */
export const invalidateWebChannelRules = (): Promise<void> =>
  refresh('channel-rules', 'channel-rule-versions');

/** A session rebuild was requested. */
export const invalidateWebSessionRebuilds = (): Promise<void> => refresh('session-rebuilds');

/** "Add to CRM": the company, companies list and visitor views show the CRM link. */
export const invalidateWebCrm = (): Promise<void> => refresh('company', 'companies', 'visitor');
