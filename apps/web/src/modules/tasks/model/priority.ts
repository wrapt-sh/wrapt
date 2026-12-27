import type { Priority } from '../types';
export const PRIORITIES = ['urgent', 'high', 'medium', 'low', 'none'] as const;
const labels: Record<Priority, string> = {
  urgent: 'Urgent',
  high: 'High',
  medium: 'Medium',
  low: 'Low',
  none: 'No priority',
};
/** The query's priority_rank, distinct from the database value (none = 0). */
export const priorityRank = (priority: Priority): number => PRIORITIES.indexOf(priority) + 1;
export const priorityLabel = (priority: Priority): string => labels[priority];
