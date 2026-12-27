import { Button, Icon, cn } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { Check, Lock, Plus } from 'lucide-react';
import type { ReactNode } from 'react';
import { EntityChip, usePeek, usePluginEnabled } from '@/shell/sdk';
import { actionStateLabel, fmtDue, fmtOffset, taskStatusLabel } from '../format';
import { listKeep, type ListKeep } from '../search-params';
import type { ActionItem } from '../types';
import { PersonDot } from './AvatarStack';
import { TaskStatusGlyph } from './TaskStatusGlyph';
import { useTaskFacts } from './TaskLine';

type KeepSearch = ListKeep;

interface RowProps {
  item: ActionItem;
  meetingKey: string;
  isPrivate: boolean;
  keep: KeepSearch;
}

const QUIET = 'whitespace-nowrap text-sm text-fg-3';

/**
 * The row (mockup `.ai`): the box, the text, the owner, D23's quiet facts (due date, the moment it
 * was said as a link into the transcript), then `tail`: the task or the way to make one.
 */
function RowFrame({
  item,
  meetingKey,
  isPrivate,
  keep,
  done,
  tail,
}: RowProps & { done: boolean; tail: ReactNode }) {
  const dismissed = item.state === 'dismissed' || item.state === 'superseded';
  const due = fmtDue(item.due_date, item.due_phrase);
  const evidence = item.evidence_ms ?? undefined;
  return (
    <li
      data-state={item.state}
      className={cn(
        'flex flex-wrap items-center gap-2.5 border-t border-line px-3 py-2.25 text-md first:border-t-0',
        dismissed && 'text-fg-3',
      )}
    >
      <span
        aria-hidden="true"
        {...(done ? { 'data-done': '' } : {})}
        className={cn(
          'grid size-3.75 flex-none place-items-center rounded-[4px] border-[1.5px]',
          done ? 'border-fg bg-fg text-bg' : 'border-line-2',
        )}
      >
        {done && <Icon icon={Check} size={11} />}
      </span>
      <span className={cn('min-w-50 flex-1', dismissed && 'line-through')}>{item.text}</span>
      {isPrivate && (
        <span
          role="img"
          aria-label="Private meeting"
          title="Private: only the people in the meeting can see this"
          className="flex text-fg-3"
        >
          <Icon icon={Lock} size={12} />
        </span>
      )}
      {item.owner && (
        <span role="img" aria-label={`Owner: ${item.owner.name}`} className="inline-flex">
          <PersonDot
            person={{
              name: item.owner.name,
              external: item.owner.external,
              user_id: item.owner.user_id ?? null,
            }}
          />
        </span>
      )}
      {due && (
        <span {...(due.title ? { title: `Said: ${due.title}` } : {})} className={QUIET}>
          {due.text}
        </span>
      )}
      {evidence !== undefined && (
        <Link
          to="/meetings/$key"
          params={{ key: meetingKey }}
          search={{
            ...listKeep(keep),
            tab: 'transcript',
            t: Math.floor(evidence / 1000),
          }}
          title="Open the transcript at this moment"
          className="font-mono text-[11.5px] whitespace-nowrap text-fg-3 hover:text-accent-ink hover:underline focus-visible:outline-2 focus-visible:outline-accent"
        >
          {fmtOffset(evidence)}
        </Link>
      )}
      {tail}
    </li>
  );
}

/** An item with a task of its own: the chip and where the task stands. */
function TaskRow(props: RowProps & { taskRef: string }) {
  const tasksOn = usePluginEnabled('tasks');
  const { status } = useTaskFacts(props.taskRef, props.item.text);
  return (
    <RowFrame
      {...props}
      done={status === 'done'}
      tail={
        !tasksOn ? null : (
          <>
            <EntityChip
              refId={props.taskRef}
              icon={status ? <TaskStatusGlyph status={status} /> : undefined}
              className="min-w-0"
            />
            {status && <span className={QUIET}>{taskStatusLabel(status)}</span>}
          </>
        )
      }
    />
  );
}

/**
 * A suggestion that is still Tasks' to decide: "Create task" opens the suggested task in the
 * shell's peek, which is Tasks' own panel with Accept, Edit and Dismiss; Meetings does not
 * import Tasks. An item from the other side of the call is shown without the action.
 */
function PlainRow(props: RowProps) {
  const peek = usePeek();
  const tasksOn = usePluginEnabled('tasks');
  const { item } = props;
  const taskRef = item.task_ref ?? undefined;
  // "Create task" opens the Tasks peek: with Tasks off it is not offered (PL7).
  const offer = tasksOn && item.state === 'suggested' && item.owner_side !== 'external';
  return (
    <RowFrame
      {...props}
      done={false}
      tail={
        <>
          {!offer && <span className={QUIET}>{actionStateLabel(item.state)}</span>}
          {offer && (
            <Button
              size="sm"
              variant="primary"
              disabled={!taskRef}
              title={taskRef ? undefined : 'Tasks does not have this suggestion yet'}
              onClick={(e) => {
                if (taskRef) void peek.open(taskRef, { invoker: e.currentTarget });
              }}
            >
              <Icon icon={Plus} size={14} />
              Create task
            </Button>
          )}
        </>
      }
    />
  );
}

export function ActionItemRow(props: RowProps) {
  const taskRef = props.item.task_ref;
  return taskRef && props.item.state !== 'suggested' ? (
    <TaskRow {...props} taskRef={taskRef} />
  ) : (
    <PlainRow {...props} />
  );
}
