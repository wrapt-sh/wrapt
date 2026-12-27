import { lazy } from 'react';
import { defineModule } from '@/shell/sdk';
import { experimentQuery, flagQuery } from './api';

const refs = () => import('./refs');
const inbox = () => import('./inbox');

export default defineModule({
  id: 'ab',
  plugin: 'ab-tests',
  label: 'A/B tests',
  icon: 'ab',
  basePath: '/ab',
  // A top-menu item after Revenue (nav.config.ts order; mockup/app.js).
  nav: { placement: 'top', order: 100 },
  gate: { feature: 'ab.enabled' },
  homeSuggestions: lazy(() => import('./home/suggestions')),
  homeLive: lazy(() => import('./home/live')),
  refs: [
    {
      prefix: 'AB',
      kind: 'experiment',
      collection: 'experiments',
      route: (ref) => ({ to: '/ab/$ref', params: { ref } }),
      entityQuery: experimentQuery,
      ChipIcon: lazy(() => refs().then((m) => ({ default: m.ExperimentChipIcon }))),
      HoverCard: lazy(() => refs().then((m) => ({ default: m.ExperimentHoverCard }))),
      Peek: lazy(() => refs().then((m) => ({ default: m.ExperimentPeek }))),
    },
    {
      prefix: 'FF',
      kind: 'flag',
      collection: 'flags',
      route: (ref) => ({ to: '/ab/flags/$ref', params: { ref } }),
      entityQuery: flagQuery,
      ChipIcon: lazy(() => refs().then((m) => ({ default: m.FlagChipIcon }))),
      HoverCard: lazy(() => refs().then((m) => ({ default: m.FlagHoverCard }))),
      Peek: lazy(() => refs().then((m) => ({ default: m.FlagPeek }))),
    },
  ],
  search: {
    experiment: lazy(() => import('./search')),
    flag: lazy(() => import('./search')),
  },
  inbox: {
    'ab.review_requested': lazy(() => inbox().then((m) => ({ default: m.ReviewRequested }))),
    'ab.srm_alert': lazy(() => inbox().then((m) => ({ default: m.SrmAlert }))),
    'ab.guardrail_alert': lazy(() => inbox().then((m) => ({ default: m.GuardrailAlert }))),
    'ab.exposure_gap': lazy(() => inbox().then((m) => ({ default: m.ExposureGap }))),
    'ab.decision_due': lazy(() => inbox().then((m) => ({ default: m.DecisionDue }))),
    'ab.flag_stale': lazy(() => inbox().then((m) => ({ default: m.FlagStale }))),
  },
  taskExtras: {
    Section: lazy(() =>
      import('./components/TaskExperiment').then((m) => ({ default: m.TaskExperimentSection })),
    ),
    Chip: lazy(() =>
      import('./components/TaskExperiment').then((m) => ({ default: m.TaskExperimentChip })),
    ),
  },
  commands: () => [
    {
      id: 'ab.new',
      title: 'New A/B test',
      keywords: ['create', 'add', 'experiment', 'test'],
      href: '/ab?new=1',
    },
  ],
});
