import { lazy } from 'react';
import { defineModule } from '@/shell/sdk';
import { findMetricCommands, metricEntityQuery } from './api';

export default defineModule({
  id: 'product',
  plugin: 'product-analytics',
  label: 'Product',
  icon: 'product',
  basePath: '/product',
  // A top-menu item right after Web (nav.config.ts order; mockup/app.js).
  nav: { placement: 'top', order: 80 },
  gate: { feature: 'product.enabled' },
  // Which app, where its events come from and how they get here (PRD-15 section 5.5). Only a
  // workspace administrator may create an app.
  setup: {
    asks: 'workspace_admin',
    Setup: lazy(() => import('./setup/ProductSetup').then((m) => ({ default: m.ProductSetup }))),
  },
  // `MET-n` (ADR-0008): a catalog metric, shown by its name wherever a chip or link names it.
  refs: [
    {
      prefix: 'MET',
      kind: 'metric',
      collection: 'metrics',
      route: (ref) => ({ to: '/product/metrics/$key', params: { key: ref } }),
      entityQuery: metricEntityQuery,
      ChipIcon: lazy(() => import('./refs').then((m) => ({ default: m.MetricChipIcon }))),
      HoverCard: lazy(() => import('./refs').then((m) => ({ default: m.MetricHoverCard }))),
      Peek: lazy(() => import('./refs').then((m) => ({ default: m.MetricPeek }))),
    },
  ],
  // The tracking health alert (DT6b I4/I5): a key event far below its baseline or off its definition.
  inbox: {
    'product.tracking_degraded': lazy(() =>
      import('./components/InboxRenderers').then((m) => ({ default: m.TrackingDegraded })),
    ),
  },
  // An agent's proposed event definition (C8, PA-FR-12).
  proposals: {
    'product.event_definition': lazy(() =>
      import('./components/ProposalRenderers').then((m) => ({
        default: m.EventDefinitionProposal,
      })),
    ),
  },
  // Admin > Product analytics: the ingestion health (PA-FR-55).
  admin: [
    {
      id: 'product',
      title: 'Product analytics',
      order: 71,
      roles: ['admin'],
      Section: lazy(() =>
        import('./admin/IngestHealthSection').then((m) => ({ default: m.IngestHealthSection })),
      ),
    },
  ],
  search: { metric: lazy(() => import('./search')) },
  commands: () => [
    {
      id: 'product.find-metric',
      title: 'Find metric',
      keywords: ['metric', 'kpi', 'catalog', 'MET'],
      placeholder: 'Metric name or MET- key',
      // The catalog is loaded once when the page opens; the palette filters it as the user types
      // (name, key and slug), and a metric opens its page.
      children: (_ctx, { signal }) => findMetricCommands(signal),
    },
  ],
});
