import { cancelReasons } from '../model/status';
import type { TaskSummary } from '../types';

/**
 * Only a dismissed suggestion (canceled and archived) keeps the suggestion-only reasons.
 * An accepted suggestion is ordinary work and cancels with the ordinary reasons.
 */
export function taskCancellationReasons(task: TaskSummary & { archived_at?: string | null }) {
  const suggestion = 'suggestion' in task && task.suggestion != null;
  const triage = suggestion && task.status === 'canceled' && task.archived_at != null;
  return cancelReasons(triage).filter((reason) => reason !== 'superseded' && reason !== 'stale');
}
