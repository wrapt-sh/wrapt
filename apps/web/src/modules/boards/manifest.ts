import { lazy } from 'react';
import { defineModule } from '@/shell/sdk';
import { boardQuery } from './api';

export default defineModule({
  id: 'boards',
  label: 'Boards',
  icon: 'boards',
  basePath: '/boards',
  // Top menu after Notes (owner's order, nav.config.ts).
  nav: { placement: 'top', order: 55 },
  gate: { feature: 'boards.enabled' },
  // The board record (role, title) may come from the persisted cache, so a stored board opens
  // while the server is unreachable (BD7b C4). Lists are not persisted.
  persist: ['boards.entity'],
  refs: [
    {
      prefix: 'B',
      kind: 'board',
      collection: 'boards',
      route: (ref) => ({ to: '/boards/$key', params: { key: ref } }),
      entityQuery: boardQuery,
      ChipIcon: lazy(() => import('./refs').then((m) => ({ default: m.BoardChipIcon }))),
      HoverCard: lazy(() => import('./refs').then((m) => ({ default: m.BoardHoverCard }))),
      Peek: lazy(() => import('./refs').then((m) => ({ default: m.BoardPeek }))),
    },
  ],
  search: { board: lazy(() => import('./search')) },
  commands: () => [
    {
      id: 'boards.new',
      title: 'New board',
      keywords: ['create', 'add', 'board', 'whiteboard', 'canvas'],
      href: '/boards?new=1',
    },
  ],
});
