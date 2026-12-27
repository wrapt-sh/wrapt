import { Pill } from '@wrapt/ui';
import { usePeopleLookup } from '@/shell/sdk';
import { personLabel, type Person } from '../model/people';
import type { Task } from '../types';
import { TaskSource, renderTaskChip, type RenderTaskChip } from './TaskSource';

function age(createdAt: string, now: Date) {
  const days = Math.floor(Math.max(0, now.getTime() - Date.parse(createdAt)) / 86_400_000);
  if (days === 0) return 'Today';
  return `${String(days)} ${days === 1 ? 'day' : 'days'} ago`;
}

export function SuggestionDetails({
  task,
  viewer,
  now = new Date(),
  renderChip = renderTaskChip,
}: {
  task: Task;
  viewer: Person;
  now?: Date;
  renderChip?: RenderTaskChip;
}) {
  const { people } = usePeopleLookup([task.suggestion?.assignee_hint]);
  return (
    <div className="space-y-3 text-sm">
      <div className="flex flex-wrap items-center gap-2 text-fg-2">
        <Pill>{task.status === 'suggested' ? 'Suggested' : 'Dismissed suggestion'}</Pill>
        {task.ai_provenance != null && <Pill>AI</Pill>}
        <time dateTime={task.created_at} title={new Date(task.created_at).toLocaleString()}>
          {age(task.created_at, now)}
        </time>
      </div>
      <TaskSource source={task.source} renderChip={renderChip} />
      <dl className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <dt className="text-fg-2">Suggested assignee</dt>
        <dd>{personLabel(task.suggestion?.assignee_hint, viewer, people)}</dd>
      </dl>
      {Boolean(task.suggestion?.duplicates.length) && (
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-fg-2">Possible duplicates</span>
          {task.suggestion?.duplicates.map((hint) => (
            <span key={hint.id}>{renderChip(hint.key, hint.title)}</span>
          ))}
        </div>
      )}
    </div>
  );
}

export function canRestoreSuggestion(task: Task, now = new Date()) {
  return (
    task.suggestion != null &&
    task.status === 'canceled' &&
    task.canceled_at != null &&
    Date.parse(task.canceled_at) >= now.getTime() - 30 * 86_400_000
  );
}
