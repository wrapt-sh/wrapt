import { isRunnerQueueReason } from './format';
import type { Thread, ThreadStatus } from './types';

/*
 * Who may do what to a thread, and in which status (AG6b D10; AG6a's `next(status, input)` rules).
 * The server decides; the screen only hides what would be refused. Lifecycle verbs, `PATCH` and
 * handover belong to the owner and to administrators; a collaborator also suspends and resumes.
 */

export type ThreadViewer = { id: string; role: string };

export type LifecycleAction =
  'suspend' | 'resume' | 'finish' | 'retry' | 'keepAwake' | 'private' | 'handover' | 'stop';

const OPEN: readonly ThreadStatus[] = [
  'queued',
  'provisioning',
  'idle',
  'running',
  'suspended',
  'resuming',
];
const LIVE: readonly ThreadStatus[] = ['provisioning', 'idle', 'running', 'resuming'];

export const isOpenStatus = (status: ThreadStatus): boolean => OPEN.includes(status);

/** The owner and administrators manage a thread. */
export const canManage = (thread: Pick<Thread, 'owner_id'>, viewer: ThreadViewer): boolean =>
  thread.owner_id === viewer.id || viewer.role === 'admin';

/** The viewer's role on the thread: `owner`, `collaborator` or `viewer` (not a member: `null`). */
export function memberRole(
  thread: Pick<Thread, 'owner_id' | 'members'>,
  viewer: ThreadViewer,
): 'owner' | 'collaborator' | 'viewer' | null {
  if (thread.owner_id === viewer.id) return 'owner';
  return thread.members.find((m) => m.user_id === viewer.id)?.role ?? null;
}

/**
 * Whether the viewer may talk to the agent, decide its approvals and switch the driver: the owner
 * and collaborators only (AG6a `Caps::talks`). Viewers, nonmembers and administrators who are not
 * members only read.
 */
export const canParticipate = (
  thread: Pick<Thread, 'owner_id' | 'members'>,
  viewer: ThreadViewer,
): boolean => {
  const role = memberRole(thread, viewer);
  return role === 'owner' || role === 'collaborator';
};

/** The lifecycle actions the viewer is offered on this thread, in menu order. */
export function lifecycleActions(
  thread: Pick<Thread, 'owner_id' | 'status' | 'handover' | 'members'>,
  viewer: ThreadViewer,
): LifecycleAction[] {
  const { status } = thread;
  const actions: LifecycleAction[] = [];
  if (!canManage(thread, viewer)) {
    // A collaborator may suspend and resume (the server's `Caps::drives`); the rest is the owner's.
    if (memberRole(thread, viewer) !== 'collaborator') return [];
    if (status === 'queued' || status === 'idle' || status === 'running') actions.push('suspend');
    if (status === 'suspended') actions.push('resume');
    return actions;
  }
  if (status === 'queued' || status === 'idle' || status === 'running') actions.push('suspend');
  if (status === 'suspended') actions.push('resume');
  if (status === 'failed') actions.push('retry');
  if (status === 'queued' || status === 'idle' || status === 'running' || status === 'suspended')
    actions.push('finish');
  if (LIVE.includes(status)) actions.push('keepAwake');
  if (isOpenStatus(status)) actions.push('private');
  if (isOpenStatus(status) && !thread.handover) actions.push('handover');
  if (status === 'queued' || LIVE.includes(status)) actions.push('stop');
  return actions;
}

/** Context references may be added and removed by the owner, collaborators and administrators. */
export function canEditContext(
  thread: Pick<Thread, 'owner_id' | 'members' | 'status'>,
  viewer: ThreadViewer,
): boolean {
  if (!isOpenStatus(thread.status)) return false;
  if (canManage(thread, viewer)) return true;
  return memberRole(thread, viewer) === 'collaborator';
}

/** Members are managed by the owner and administrators. */
export function canEditMembers(
  thread: Pick<Thread, 'owner_id' | 'members' | 'status'>,
  viewer: ThreadViewer,
): boolean {
  return isOpenStatus(thread.status) && canManage(thread, viewer);
}

/**
 * "Continue on another runner" (OV4e D6): the owner of a queued thread that waits for its runner,
 * whatever the runner reason. Not an administrator: the server answers 403 to anyone else.
 */
export function canContinueOnRunner(
  thread: Pick<Thread, 'owner_id' | 'status' | 'queue_reason'>,
  viewer: ThreadViewer,
): boolean {
  const reason = thread.queue_reason;
  return (
    thread.owner_id === viewer.id &&
    thread.status === 'queued' &&
    reason != null &&
    isRunnerQueueReason(reason)
  );
}
