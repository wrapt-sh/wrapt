import { useRouteContext } from '@tanstack/react-router';
import { lazy } from 'react';
import { useEntity, type PeekComponentProps, type RefComponentProps } from '@/shell/sdk';
import { TaskHoverCardView } from './components/TaskHoverCard';
import type { Task } from './types';
import { useViewerZone } from './hooks/use-viewer-zone';

const Peek = lazy(() => import('./components/TaskPeek'));
const PeekHeader = lazy(() =>
  import('./components/TaskPeek').then((module) => ({ default: module.TaskPeekHeader })),
);
export function TaskPeek(props: PeekComponentProps) {
  return <Peek {...props} />;
}

export function TaskPeekHeader(props: RefComponentProps) {
  return <PeekHeader {...props} />;
}

export function TaskHoverCard({ refId }: RefComponentProps) {
  const { shell } = useRouteContext({ from: '__root__' });
  const zone = useViewerZone();
  const query = useEntity(refId);
  const task = query.data as Task | undefined;
  if (query.isError) return <p className="text-sm text-fg-2">Unavailable</p>;
  if (!task)
    return (
      <p role="status" className="text-sm text-fg-2">
        Loading task…
      </p>
    );
  return <TaskHoverCardView task={task} viewer={shell.user} now={new Date()} zone={zone} />;
}
