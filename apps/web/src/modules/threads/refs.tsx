import { AgentMark, buttonVariants } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import {
  EntityChip,
  PersonName,
  useEntity,
  usePluginEnabled,
  type RefComponentProps,
} from '@/shell/sdk';
import { StatusPill } from './components/StatusPill';
import { agentName } from './format';
import { ThreadStatusGlyph } from './ThreadChipGlyph';
import type { Thread, ThreadSummary } from './types';

/** The chip's glyph: the thread status (`chip_state`). */
export function ThreadChipIcon({ status }: { status: string | null }) {
  return <ThreadStatusGlyph status={status} />;
}

type Row = ThreadSummary & Partial<Pick<Thread, 'goal' | 'machine' | 'last_activity_at'>>;

/** The thread behind a ref, from the entity query only. */
function useThread(refId: string): { thread: Row | undefined; failed: boolean } {
  const query = useEntity(refId);
  return { thread: query.data as Row | undefined, failed: query.isError };
}

function TaskChip({ thread }: { thread: Row }) {
  const tasksOn = usePluginEnabled('tasks');
  const task = thread.task;
  if (!task) return null;
  // Tasks off (PL7): the task is plain text, no chip that would link to or read a task.
  if (!tasksOn) return <span className="text-sm text-fg-2">{task.title ?? task.ref}</span>;
  const state =
    task.state === 'restricted' || task.state === 'deleted' || task.state === 'unavailable'
      ? task.state
      : task.state === 'archived'
        ? 'archived'
        : 'active';
  return <EntityChip refId={task.ref} title={task.title ?? undefined} state={state} />;
}

function Who({ thread }: { thread: Row }) {
  return (
    <p className="flex flex-wrap items-center gap-1.5 text-sm text-fg-2">
      <AgentMark agent={thread.agent} label={agentName(thread.agent)} size="sm" />
      <span>{agentName(thread.agent)}</span>
      <span aria-hidden="true">·</span>
      <PersonName userId={thread.owner_id} />
    </p>
  );
}

function Summary({ thread }: { thread: Row }) {
  return (
    <div className="flex max-w-80 flex-col gap-1.5">
      <p className="text-md font-medium">{thread.title}</p>
      <div>
        <StatusPill thread={thread} />
      </div>
      <Who thread={thread} />
      <TaskChip thread={thread} />
    </div>
  );
}

export function ThreadHoverCard({ refId }: RefComponentProps) {
  const { thread, failed } = useThread(refId);
  if (failed) return <p className="text-sm text-fg-2">Could not load this thread.</p>;
  if (!thread) return <p className="text-sm text-fg-2">Loading…</p>;
  return <Summary thread={thread} />;
}

export function ThreadPeek({ refId }: RefComponentProps) {
  const { thread, failed } = useThread(refId);
  if (failed) return <p className="text-md text-fg-2">Could not load this thread.</p>;
  if (!thread) return <p className="text-md text-fg-2">Loading…</p>;
  const activity = thread.last_activity_at ?? null;
  return (
    <div className="flex flex-col gap-3">
      <p className="text-md font-medium">{thread.title}</p>
      <div>
        <StatusPill thread={thread} />
      </div>
      <Who thread={thread} />
      <TaskChip thread={thread} />
      {thread.goal ? <p className="line-clamp-4 text-md text-fg-2">{thread.goal}</p> : null}
      {thread.machine ? (
        <p className="text-sm text-fg-2">
          Machine <span className="font-mono">{thread.machine.label}</span>
        </p>
      ) : null}
      {activity ? (
        <p className="text-sm text-fg-2">
          Last activity <time dateTime={activity}>{new Date(activity).toLocaleString()}</time>
        </p>
      ) : null}
      <div>
        <Link
          to="/threads/$key"
          params={{ key: thread.key }}
          className={buttonVariants({ variant: 'primary', size: 'sm' })}
        >
          Open thread
        </Link>
      </div>
    </div>
  );
}
