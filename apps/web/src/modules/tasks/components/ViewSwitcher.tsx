import type { BuiltInView } from '../types';
import type { ChangeTaskSearch, TaskSearch } from '../hooks/task-search';
import { TaskSelect } from './TaskSelect';

const myLabels: Record<string, string> = {
  my_assigned: 'Assigned',
  my_created: 'Created',
  my_subscribed: 'Subscribed',
};
export function ViewSwitcher({
  views,
  state,
  suggested,
  onChange,
}: {
  views: readonly BuiltInView[];
  state: TaskSearch;
  suggested: number;
  onChange: ChangeTaskSearch;
}) {
  return (
    <TaskSelect
      appearance="ghost"
      label="View"
      value={state.builtin ?? 'all_tasks'}
      options={[
        { value: 'all_tasks', label: 'All tasks' },
        ...views.map((view) => ({
          value: view.id,
          label:
            view.id === 'suggested'
              ? `Suggested (${String(suggested)})`
              : (myLabels[view.id] ?? view.name),
          ...(view.id.startsWith('my_') ? { group: 'My tasks' } : {}),
        })),
      ]}
      onChange={(id) => {
        const view = views.find((v) => v.id === id);
        if (!view && id !== 'all_tasks') return;
        onChange({
          builtin: id === 'all_tasks' ? undefined : (id as TaskSearch['builtin']),
          view: view?.layout.view === 'list' ? 'list' : 'board',
          group: view?.id === 'suggested' ? 'none' : undefined,
          done: view?.layout.completed_window,
          suggested: view?.layout.include_suggested ? 1 : undefined,
          q: undefined,
          type: undefined,
          owner: undefined,
          saved: undefined,
        });
      }}
    />
  );
}
