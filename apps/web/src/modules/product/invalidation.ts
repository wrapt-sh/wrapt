import type { Query } from '@tanstack/react-query';
import { invalidateQueries } from '@/shell/sdk';

/*
 * Precise invalidation for the Product module (ADR-0021 §5a). A write refreshes the key families
 * it can change, named here as an allow-list, so a new auxiliary key keeps its `staleTime` until
 * it is added. Only the "Reload" buttons refresh the whole module (`invalidateProduct`).
 */

const inModule = (q: Query): boolean => q.queryKey[0] === 'product';

const auxNamed =
  (names: ReadonlySet<string>) =>
  (q: Query): boolean =>
    inModule(q) && q.queryKey[1] === 'aux' && names.has(String(q.queryKey[2]));

const METRIC_AUX: ReadonlySet<string> = new Set([
  'catalog-metrics',
  'catalog-metric',
  'metric-versions',
  'metric-usages',
  'dashboards',
  // Saved insights embed metrics, so a deprecated or new metric changes what they show.
  'insights',
  // Certifying a version changes the default version a series query without a pin returns.
  'metric-series',
  // Event drawers list the metrics that use them.
  'event-definition',
]);
const EVENT_AUX: ReadonlySet<string> = new Set([
  'event-definition',
  'catalog-events',
  'registry-events',
  // A deprecated event changes which metrics use it and their catalog rows.
  'metric-usages',
  'catalog-metrics',
  // The detailed metric carries warnings derived from the status of its events.
  'catalog-metric',
]);
const ANNOTATION_AUX: ReadonlySet<string> = new Set([
  'annotations',
  'annotations-page',
  'annotation',
  // The change-impact view is built from the annotations.
  'impact',
]);
const INSIGHT_AUX: ReadonlySet<string> = new Set(['insights', 'dashboards']);

/** Every product read again: for the "Reload" buttons (a person asked for fresh data). */
export const invalidateProduct = (): Promise<void> => invalidateQueries({ predicate: inModule });

/** A metric was created or certified or deprecated: its entity (`ref`, or all), catalog, versions, usages, dashboards. */
export const invalidateProductMetrics = (ref?: string): Promise<void> => {
  const aux = auxNamed(METRIC_AUX);
  const entity = (q: Query): boolean =>
    inModule(q) && q.queryKey[1] === 'entity' && (ref === undefined || q.queryKey[2] === ref);
  return invalidateQueries({ predicate: (q) => aux(q) || entity(q) });
};

/** An event definition was approved, edited or deprecated. */
export const invalidateProductEvents = (): Promise<void> =>
  invalidateQueries({ predicate: auxNamed(EVENT_AUX) });

/** An annotation (change) was created or archived. */
export const invalidateProductAnnotations = (): Promise<void> =>
  invalidateQueries({ predicate: auxNamed(ANNOTATION_AUX) });

/** A saved insight was created or edited. */
export const invalidateProductInsights = (): Promise<void> =>
  invalidateQueries({ predicate: auxNamed(INSIGHT_AUX) });
