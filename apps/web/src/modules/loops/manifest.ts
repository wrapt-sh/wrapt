import { lazy } from 'react';
import { defineModule } from '@/shell/sdk';
import { loopQuery } from './api';

export default defineModule({
  id: 'loops',
  label: 'Loops',
  icon: 'loops',
  basePath: '/loops',
  // A top-menu item after Threads (nav.config.ts order, D10).
  nav: { placement: 'top', order: 60 },
  gate: { feature: 'loops.enabled' },
  navCount: lazy(() => import('./nav-count')),
  homeLive: lazy(() => import('./home/live')),
  refs: [
    {
      prefix: 'L',
      kind: 'loop',
      collection: 'loops',
      childCollections: { run: 'loop_runs' },
      route: (ref, parsed) =>
        parsed.child
          ? {
              to: '/loops/$key/runs/$run',
              params: { key: `L-${String(parsed.number)}`, run: String(parsed.child.number) },
            }
          : { to: '/loops/$key', params: { key: ref } },
      entityQuery: loopQuery,
      ChipIcon: lazy(() => import('./refs').then((m) => ({ default: m.LoopChipIcon }))),
      HoverCard: lazy(() => import('./refs').then((m) => ({ default: m.LoopHoverCard }))),
      Peek: lazy(() => import('./refs').then((m) => ({ default: m.LoopPeek }))),
    },
  ],
  search: { loop: lazy(() => import('./search')) },
  inbox: {
    'loops.run_failed': lazy(() => import('./inbox').then((m) => ({ default: m.RunFailed }))),
    'loops.auto_paused': lazy(() => import('./inbox').then((m) => ({ default: m.AutoPaused }))),
    'loops.permission_revoked': lazy(() =>
      import('./inbox').then((m) => ({ default: m.PermissionRevoked })),
    ),
  },
  admin: [
    {
      id: 'freeze',
      title: 'Loops',
      order: 60,
      roles: ['admin'],
      group: 'agents',
      Section: lazy(() => import('./admin').then((m) => ({ default: m.LoopsAdminSection }))),
    },
  ],
  commands: () => [
    {
      id: 'loops.new',
      title: 'New loop',
      keywords: ['create', 'add', 'automation', 'repeat'],
      href: '/loops?new=1',
    },
  ],
});
