import { EntityChip, useEntity, usePluginEnabled } from '@/shell/sdk';
import { taskStatusLabel } from '../format';

/**
 * What a task ref shows: its title and where it stands. A task that cannot be read (not allowed,
 * or gone) shows `fallback`, the action item's text, never the bare key. With Tasks off (PL7) the
 * task is not read at all and `fallback` is all there is.
 */
export function useTaskFacts(
  taskRef: string,
  fallback: string,
): { title: string; status: string | undefined } {
  const tasksOn = usePluginEnabled('tasks');
  const entity = useEntity(tasksOn ? taskRef : '');
  const task = entity.data as { title?: string; status?: string } | undefined;
  return { title: task?.title ?? fallback, status: task?.status };
}

/** One task of the meeting: its chip and, quietly, where it stands (the rail's line). */
export function TaskLine({ taskRef, fallback }: { taskRef: string; fallback: string }) {
  const tasksOn = usePluginEnabled('tasks');
  const { title, status } = useTaskFacts(taskRef, fallback);
  // Tasks off: the task's text, no chip that would link to Tasks.
  if (!tasksOn) return <div className="min-w-0 truncate text-sm">{fallback}</div>;
  return (
    <div className="flex min-w-0 items-center gap-2 text-sm">
      <EntityChip refId={taskRef} title={title} className="min-w-0" />
      {status && (
        <span className="ml-auto whitespace-nowrap text-fg-3">{taskStatusLabel(status)}</span>
      )}
    </div>
  );
}
