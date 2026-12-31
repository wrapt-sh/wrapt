import { contribute, defineModule, taskExtrasPoint } from '@wrapt/plugin-web-sdk';
import { lazy } from 'react';
import { counterQuery, MODULE } from './api';
import { CountersIcon } from './Icon';

export default defineModule({
  id: MODULE,
  label: 'Counters',
  description: 'Numbers that people count',
  icon: 'counters',
  Icon: CountersIcon,
  basePath: '/counters',
  nav: { placement: 'top', order: 200 },
  refs: [
    {
      prefix: 'CNT',
      kind: 'counter',
      collection: 'counters',
      route: (ref) => ({ to: '/counters/$key', params: { key: ref } }),
      entityQuery: counterQuery,
      ChipIcon: () => null,
    },
  ],
  search: { counter: lazy(() => import('./SearchRow')) },
  commands: () => [{ id: 'counters.open', title: 'Open counters', href: '/counters' }],
  settings: [
    { id: 'counters', title: 'Counters', order: 200, Section: lazy(() => import('./Settings')) },
  ],
  contributes: [contribute(taskExtrasPoint, { Section: lazy(() => import('./TaskCounters')) })],
});
