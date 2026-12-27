import { StatusGlyph } from '@wrapt/ui';
import { createElement, lazy } from 'react';
import { defineModule, type ChipIconProps } from '@/shell/sdk';
import { taskQuery } from './api';

const statuses = {
  suggested: ['suggested', 'Suggested'],
  backlog: ['backlog', 'Backlog'],
  todo: ['todo', 'To do'],
  in_progress: ['doing', 'In progress'],
  in_review: ['review', 'In review'],
  done: ['done', 'Done'],
  canceled: ['canceled', 'Canceled'],
} as const;

const ChipIcon = ({ status }: ChipIconProps) => {
  const [glyph, label] =
    status && Object.hasOwn(statuses, status)
      ? statuses[status as keyof typeof statuses]
      : statuses.todo;
  return createElement(StatusGlyph, { status: glyph, label, size: 12 });
};

export default defineModule({
  id: 'tasks',
  label: 'Tasks',
  icon: 'tasks',
  basePath: '/tasks',
  nav: { placement: 'top', order: 20 },
  refs: [
    {
      prefix: 'T',
      kind: 'task',
      collection: 'tasks',
      route: (ref) => ({ to: '/tasks/$key', params: { key: ref } }),
      entityQuery: taskQuery,
      ChipIcon,
      HoverCard: lazy(() => import('./refs').then((module) => ({ default: module.TaskHoverCard }))),
      Peek: lazy(() => import('./refs').then((module) => ({ default: module.TaskPeek }))),
      PeekHeaderExtras: lazy(() =>
        import('./refs').then((module) => ({ default: module.TaskPeekHeader })),
      ),
      peekRendersTitle: true,
      peekLayout: 'rail',
    },
  ],
  homeSuggestions: lazy(() => import('./home/suggestions')),
  search: { task: lazy(() => import('./search')) },
  commands: () => [
    { id: 'tasks.new', title: 'New task', keywords: ['create', 'add'], href: '/tasks?new=1' },
    { id: 'tasks.my', title: 'My tasks', href: '/tasks?owner=me' },
    { id: 'tasks.suggested', title: 'Suggested tasks', href: '/tasks?builtin=suggested&view=list' },
  ],
  gate: { feature: 'tasks.enabled' },
});
