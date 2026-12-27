import type { Person } from '../model/people';
import type { Task } from '../types';
import { SuggestionActions } from './SuggestionActions';
import { SuggestionDetails } from './SuggestionDetails';

export function SuggestionPanel({ task, viewer }: { task: Task; viewer: Person }) {
  if (task.status !== 'suggested' && !(task.status === 'canceled' && task.suggestion)) return null;
  return (
    <div className="space-y-4 rounded-md border border-line-2 bg-sunken p-4">
      <h2 className="text-lg font-semibold">Suggestion</h2>
      <SuggestionDetails task={task} viewer={viewer} />
      <SuggestionActions task={task} />
    </div>
  );
}
