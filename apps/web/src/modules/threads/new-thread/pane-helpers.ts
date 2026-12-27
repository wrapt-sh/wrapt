import { toApiError } from '@wrapt/api-client/query';
import { problemReason } from '../errors';
import { fieldErrors } from '../form-errors';
import type { Thread } from '../types';
import { taskOnlyMessage, type NewThreadDraft } from './draft';

const PROJECT_ARCHIVED = 'This project was archived; switch to another project';

/** Which place under the composer shows a field's `422` message. */
export type Target = 'machine' | 'branch' | 'project' | 'model' | 'permission' | 'plus' | 'line';

const TARGET_OF: Record<string, Target> = {
  runner: 'machine',
  size: 'machine',
  image_channel: 'machine',
  keep_awake_hours: 'machine',
  base_branch: 'branch',
  project: 'project',
  agent: 'model',
  model: 'model',
  effort: 'model',
  fast: 'model',
  plan_first: 'plus',
  autonomy: 'permission',
  hold_first_input: 'plus',
  message: 'line',
  task: 'line',
  skills: 'line',
};

/** The server's field errors, each placed under the chip that names its field (first one wins). */
export function placeErrors(error: unknown): Partial<Record<Target, string>> {
  const reason = problemReason(error);
  const placed: Partial<Record<Target, string>> = {};
  for (const [pointer, message] of Object.entries(fieldErrors(error))) {
    const field = pointer.split('/')[0] ?? pointer;
    const target = TARGET_OF[field] ?? 'line';
    placed[target] ??=
      field === 'project' && reason === 'project_archived' ? PROJECT_ARCHIVED : message;
  }
  return placed;
}

/**
 * Whether the server stored this refusal for the request's idempotency key and body, so the same
 * key would only replay it (ADR-0004, the idempotency layer keeps every response but a 5xx and a
 * 429): every 4xx but a 429 and the layer's own `409 idempotency_in_progress`. A refused replay of a
 * create that succeeded (`completed_status` 2xx) is kept too: that thread exists, and a new key
 * would start a second one. A lost response or a 5xx keeps the key, so a retry cannot double-send.
 */
export function refusalIsStored(error: unknown): boolean {
  const api = toApiError(error);
  if (api.status < 400 || api.status >= 500 || api.status === 429) return false;
  if (api.code === 'idempotency_in_progress') return false;
  const completed = api.problem?.completed_status;
  return completed === undefined || completed < 200 || completed >= 300;
}

/**
 * The draft `?from=TH-n` puts in place of the current one (the recovery link of a missing start
 * branch): the thread's first message and settings, and every choice it lacks cleared, so nothing
 * of an abandoned draft survives. A goal that is D2's sentence for the thread's task gives no text,
 * so the new send is titled after the task again. Keep-awake and the start branch are not copied:
 * the thread has no hours, only a time, and the recovery is for a branch that does not exist.
 */
export function recoveryDraft(thread: Thread): NewThreadDraft {
  const task = thread.task ? { ref: thread.task.ref, title: thread.task.title ?? null } : null;
  const taskOnly = task !== null && thread.goal === taskOnlyMessage(task.ref);
  return {
    text: taskOnly ? '' : thread.goal,
    task,
    agent: thread.agent,
    model: thread.model,
    effort: thread.effort ?? undefined,
    fast: thread.fast,
    autonomy: thread.autonomy,
    runner: thread.runner?.name,
    size: thread.size,
    imageChannel: thread.image_channel,
    keepAwakeHours: undefined,
    baseBranch: undefined,
    skills: thread.skills
      ? thread.skills.filter((skill) => !skill.builtin).map((skill) => skill.name)
      : undefined,
  };
}
