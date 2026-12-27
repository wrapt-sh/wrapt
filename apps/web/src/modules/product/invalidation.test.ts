import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { QueryClient } from '@tanstack/react-query';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const holder = vi.hoisted(() => ({ qc: undefined as unknown as QueryClient }));
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  invalidateQueries: (filters: Parameters<QueryClient['invalidateQueries']>[0]) =>
    holder.qc.invalidateQueries(filters),
}));

import {
  annotationQuery,
  annotationsPageQuery,
  annotationsQuery,
  catalogDimensionsQuery,
  catalogEventsQuery,
  catalogMetricQuery,
  catalogMetricsQuery,
  dashboardsQuery,
  eventDefinitionQuery,
  impactQuery,
  ingestHealthQuery,
  insightsQuery,
  metricEntityQuery,
  metricUsagesQuery,
  metricVersionsQuery,
  propertiesQuery,
  registryEventsQuery,
  workspacesPageQuery,
} from './api';
import {
  invalidateProduct,
  invalidateProductAnnotations,
  invalidateProductEvents,
  invalidateProductInsights,
  invalidateProductMetrics,
} from './invalidation';

const KEYS = {
  entity: metricEntityQuery('MET-1').queryKey,
  entityOther: metricEntityQuery('MET-2').queryKey,
  catalogMetrics: catalogMetricsQuery().queryKey,
  catalogMetric: catalogMetricQuery('MET-1').queryKey,
  usages: metricUsagesQuery('MET-1').queryKey,
  versions: metricVersionsQuery('MET-1').queryKey,
  dashboards: dashboardsQuery().queryKey,
  eventDefinition: eventDefinitionQuery('app', 'signup').queryKey,
  catalogEvents: catalogEventsQuery().queryKey,
  registryEvents: registryEventsQuery().queryKey,
  annotations: annotationsQuery().queryKey,
  annotationsPage: annotationsPageQuery({}, undefined).queryKey,
  annotation: annotationQuery('A-1').queryKey,
  insights: insightsQuery().queryKey,
  properties: propertiesQuery().queryKey,
  dimensions: catalogDimensionsQuery().queryKey,
  health: ingestHealthQuery('app', 24).queryKey,
  workspaces: workspacesPageQuery({}, undefined).queryKey,
  series: ['product', 'aux', 'metric-series', { metric: 'MET-1' }],
  impact: impactQuery({} as Parameters<typeof impactQuery>[0]).queryKey,
  other: ['tasks', 'list', 'tasks', {}],
} as const;

const METRICS = [
  KEYS.entity,
  KEYS.catalogMetrics,
  KEYS.catalogMetric,
  KEYS.usages,
  KEYS.versions,
  KEYS.dashboards,
  KEYS.insights,
  KEYS.series,
  KEYS.eventDefinition,
];
const EVENTS = [
  KEYS.eventDefinition,
  KEYS.catalogEvents,
  KEYS.registryEvents,
  KEYS.usages,
  KEYS.catalogMetrics,
  KEYS.catalogMetric,
];
const ANNOTATIONS = [KEYS.annotations, KEYS.annotationsPage, KEYS.annotation, KEYS.impact];
const INSIGHTS = [KEYS.insights, KEYS.dashboards];

const stale = (key: readonly unknown[]): boolean | undefined =>
  holder.qc.getQueryState(key)?.isInvalidated;

function expectOnly(reached: readonly (readonly unknown[])[]): void {
  for (const key of Object.values(KEYS)) {
    expect(stale(key), JSON.stringify(key)).toBe(reached.includes(key));
  }
}

beforeEach(() => {
  holder.qc = new QueryClient();
  for (const key of Object.values(KEYS)) holder.qc.setQueryData(key, { ok: true });
});

describe('Product precise invalidation (ADR-0021 5a)', () => {
  it('a metric write reaches the metric families and nothing else', async () => {
    await invalidateProductMetrics();
    expectOnly([...METRICS, KEYS.entityOther]);
  });

  it('a metric write with a ref leaves other metric entities alone', async () => {
    await invalidateProductMetrics('MET-1');
    expectOnly(METRICS);
  });

  it('an event definition write reaches the event families only', async () => {
    await invalidateProductEvents();
    expectOnly(EVENTS);
  });

  it('an annotation write reaches the annotation families only', async () => {
    await invalidateProductAnnotations();
    expectOnly(ANNOTATIONS);
  });

  it('an insight write reaches the insights only', async () => {
    await invalidateProductInsights();
    expectOnly(INSIGHTS);
  });

  it('Reload refreshes the whole module but not another module', async () => {
    await invalidateProduct();
    for (const key of Object.values(KEYS).filter((k) => k[0] === 'product'))
      expect(stale(key)).toBe(true);
    expect(stale(KEYS.other)).toBe(false);
  });
});

function sources(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) return sources(path);
    return /\.tsx?$/.test(name) && !/\.(test|stories)\.tsx?$/.test(name) ? [path] : [];
  });
}

describe('Product writes', () => {
  it('only invalidation.ts holds the module-wide predicate', () => {
    const offenders = sources(import.meta.dirname).filter(
      (p) =>
        !p.endsWith('invalidation.ts') &&
        /queryKey\[0\]\s*===\s*'product'/.test(readFileSync(p, 'utf8')),
    );
    expect(offenders).toEqual([]);
  });

  it('api.ts writes call the narrow helpers, never invalidateProduct', () => {
    const src = readFileSync(join(import.meta.dirname, 'api.ts'), 'utf8');
    expect(src).not.toMatch(/await invalidateProduct\(\)/);
  });
});
