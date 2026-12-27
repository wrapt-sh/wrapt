import type { NewTaskPrefill } from '../hooks/task-search';
import type { GroupKey, Priority, TaskStatus, TaskSummary, TaskType } from '../types';
import { addDays, endOfWeek, localDate } from './dates';
import { personLabel, type PeopleLookup, type Person } from './people';
import { priorityLabel } from './priority';
import { statusLabel } from './status';

export const groupField = (group: string): string => (group === 'label' ? 'labels' : group);
export const groupUrl = (group: string): string => (group === 'labels' ? 'label' : group);
/** Whitespace is invalid in aria-activedescendant ids. A colon cannot be an encoded label. */
export const groupKeyId = (key: GroupKey): string =>
  key === null ? ':' : encodeURIComponent(String(key));
const dueLabels: Record<string, string> = {
  overdue: 'Overdue',
  today: 'Today',
  this_week: 'This week',
  next_week: 'Next week',
  later: 'Later',
  earlier: 'Earlier',
};
export function groupLabel(
  key: GroupKey,
  group: string,
  viewer: Person,
  types: readonly TaskType[],
  parentTitles: readonly Pick<TaskSummary, 'key' | 'title'>[] = [],
  people: PeopleLookup = new Map(),
): string {
  if (group === 'status') return statusLabel(key as TaskStatus);
  if (group === 'assignee')
    return key === viewer.id
      ? viewer.name
      : personLabel(key === null ? null : String(key), viewer, people);
  if (group === 'priority') return priorityLabel(key as Priority);
  if (group === 'type') return types.find((t) => t.key === key)?.label ?? String(key);
  if (group === 'due')
    return key === null ? 'No due date' : (dueLabels[String(key)] ?? String(key));
  if (groupField(group) === 'labels') return key === null ? 'No label' : String(key);
  if (group === 'parent') {
    if (key === null) return 'No parent';
    const parent = parentTitles.find((row) => row.key === key);
    return parent ? `${parent.key} · ${parent.title}` : String(key);
  }
  return 'Tasks';
}
export function groupPrefill(
  key: GroupKey,
  group: string,
  clock: { now: Date; zone: string } = { now: new Date(), zone: 'UTC' },
): NewTaskPrefill {
  if (key === null) return {};
  if (group === 'status')
    return key === 'suggested'
      ? { status: 'suggested', mode: 'suggest' }
      : key === 'canceled'
        ? { status: 'canceled', cancel_reason: 'wont_do' }
        : { status: key as TaskStatus };
  if (group === 'assignee') return { assignee_id: typeof key === 'string' ? key : null };
  if (group === 'priority') return { priority: key as Priority };
  if (group === 'type') return { type: String(key) };
  if (groupField(group) === 'labels') return { labels: [String(key)] };
  if (group === 'parent') return { parent: String(key) };
  if (group === 'due') {
    const today = localDate(clock.now, clock.zone);
    if (key === 'today') return { due_date: today };
    if (key === 'this_week') return { due_date: endOfWeek(today) };
    if (key === 'next_week') return { due_date: addDays(endOfWeek(today), 7) };
  }
  return {};
}
