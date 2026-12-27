import { lazy } from 'react';
import { defineModule } from '@/shell/sdk';
import { noteQuery } from './api';

export default defineModule({
  id: 'notes',
  label: 'Notes',
  icon: 'notes',
  basePath: '/notes',
  nav: { placement: 'top', order: 50 },
  gate: { feature: 'notes.enabled' },
  refs: [
    {
      prefix: 'N',
      kind: 'note',
      collection: 'notes',
      route: (ref) => ({ to: '/notes/$key', params: { key: ref } }),
      entityQuery: noteQuery,
      ChipIcon: lazy(() => import('./refs').then((m) => ({ default: m.NoteChipIcon }))),
      HoverCard: lazy(() => import('./refs').then((m) => ({ default: m.NoteHoverCard }))),
      Peek: lazy(() => import('./refs').then((m) => ({ default: m.NotePeek }))),
    },
  ],
  search: { note: lazy(() => import('./search')) },
  commands: () => [
    {
      id: 'notes.new',
      title: 'New page',
      keywords: ['create', 'add', 'note'],
      href: '/notes?new=1',
    },
    {
      id: 'notes.library',
      title: 'Open library',
      keywords: ['teamspaces', 'recents', 'private', 'pages'],
      href: '/notes/library',
    },
    {
      id: 'notes.trash',
      title: 'Open trash',
      keywords: ['deleted', 'restore'],
      href: '/notes/trash',
    },
  ],
});
