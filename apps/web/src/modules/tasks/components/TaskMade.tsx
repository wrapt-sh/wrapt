import { IntegrationLabel, PersonName } from '@/shell/sdk';
import { shortDate } from '../model/dates';
import type { Task } from '../types';

/** Who created the task and when, and its last change: the foot of the rail (mockup `.tv-made`). */
export function TaskMade({ task, zone }: { task: Task; zone: string }) {
  const { user_id, via } = task.created_by;
  return (
    <div className="text-sm leading-4.5 text-fg-3">
      <p>
        Created <time dateTime={task.created_at}>{shortDate(task.created_at, zone)}</time> by{' '}
        {via.type === 'integration' ? (
          <IntegrationLabel actor={via} />
        ) : (
          <PersonName userId={user_id} actorKind={via.type} />
        )}
      </p>
      <p>
        Updated <time dateTime={task.updated_at}>{shortDate(task.updated_at, zone)}</time>
      </p>
    </div>
  );
}
