import type { CancelReason, StatusCategory, TaskStatus } from '../types';

export const STATUSES = [
  'suggested',
  'backlog',
  'todo',
  'in_progress',
  'in_review',
  'done',
  'canceled',
] as const;
export const BOARD_STATUSES = ['backlog', 'todo', 'in_progress', 'in_review', 'done'] as const;
const labels: Record<TaskStatus, string> = {
  suggested: 'Suggested',
  backlog: 'Backlog',
  todo: 'To do',
  in_progress: 'In progress',
  in_review: 'In review',
  done: 'Done',
  canceled: 'Canceled',
};
const categories: Record<TaskStatus, StatusCategory> = {
  suggested: 'triage',
  backlog: 'backlog',
  todo: 'unstarted',
  in_progress: 'started',
  in_review: 'started',
  done: 'completed',
  canceled: 'canceled',
};
export const statusLabel = (status: TaskStatus): string => labels[status];
export const statusCategory = (status: TaskStatus): StatusCategory => categories[status];
export const cancelReasons = (suggestion: boolean): readonly CancelReason[] =>
  suggestion
    ? ['dismissed', 'superseded', 'stale', 'duplicate']
    : ['wont_do', 'duplicate', 'obsolete'];
const reasonLabels: Record<CancelReason, string> = {
  wont_do: "Won't do",
  duplicate: 'Duplicate',
  obsolete: 'Obsolete',
  dismissed: 'Dismissed',
  superseded: 'Superseded',
  stale: 'Stale',
};
export const cancelReasonLabel = (reason: CancelReason): string => reasonLabels[reason];
