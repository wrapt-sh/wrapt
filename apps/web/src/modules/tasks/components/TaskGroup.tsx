import { Icon } from '@wrapt/ui';
import { Plus } from 'lucide-react';
import { useWriteState } from '@/shell/sdk';
import type { NewTaskPrefill } from '../hooks/task-search';
import type { Bucket } from '../query/buckets';
import { groupPrefill } from '../model/groups';
import { TaskGroupIcon } from './TaskGroupIcon';

export { groupLabel, groupPrefill } from '../model/groups';
export function TaskGroupHeader({
  bucket,
  group,
  label,
  onNewTask,
  clock,
}: {
  bucket: Bucket;
  group: string;
  label: string;
  onNewTask: (prefill: NewTaskPrefill) => void;
  clock?: { now: Date; zone: string };
}) {
  const state = useWriteState();
  return (
    <div className="sticky top-0 z-10 flex h-9 items-center gap-2 border-b border-line bg-sunken px-6">
      <TaskGroupIcon bucket={bucket} group={group} />
      <h2 className="flex-1 text-base font-medium">
        {label}{' '}
        <span className="ml-1 font-normal text-fg-3" aria-live="polite">
          {bucket.count}
        </span>
      </h2>
      <button
        type="button"
        className="inline-grid size-5.5 place-items-center rounded-[5px] text-fg-3 outline-offset-2 hover:bg-hover hover:text-fg focus-visible:outline-2 focus-visible:outline-accent"
        aria-label={`New task in ${label}`}
        disabled={state.disabled}
        title={state.label ?? undefined}
        onClick={() => {
          onNewTask(groupPrefill(bucket.key, group, clock));
        }}
      >
        <Icon icon={Plus} size={14} />
      </button>
    </div>
  );
}
