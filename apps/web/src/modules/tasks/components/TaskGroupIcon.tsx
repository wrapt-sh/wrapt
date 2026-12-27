import { Icon } from '@wrapt/ui';
import { CalendarDays, ListTree, Tag } from 'lucide-react';
import type { Bucket } from '../query/buckets';
import type { TaskStatus } from '../types';
import { TaskStatusIcon } from './TaskStatus';

export function TaskGroupIcon({ bucket, group }: { bucket: Bucket; group: string }) {
  if (group === 'status') return <TaskStatusIcon status={bucket.key as TaskStatus} />;
  if (group === 'labels' || group === 'label') {
    const label = bucket.items
      .flatMap((task) => task.labels)
      .find((label) => label.name === bucket.key);
    return label ? (
      <span
        aria-hidden="true"
        className="size-2 shrink-0 rounded-full"
        style={{ backgroundColor: label.color || 'var(--fg-3)' }}
      />
    ) : (
      <Icon icon={Tag} size={14} className="text-fg-3" />
    );
  }
  if (group === 'due' || group === 'parent')
    return (
      <Icon icon={group === 'due' ? CalendarDays : ListTree} size={14} className="text-fg-3" />
    );
  return null;
}
