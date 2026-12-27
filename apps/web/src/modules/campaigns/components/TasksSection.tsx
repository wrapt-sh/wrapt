import { toApiError } from '@wrapt/api-client/query';
import { Button, Icon, Input, StatusGlyph } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { Plus } from 'lucide-react';
import { useId, useState } from 'react';
import { EntityChip, notify, usePeek, usePluginEnabled } from '@/shell/sdk';
import { acceptCampaignTask, addTask, tasksQuery } from '../api';
import { formatDay } from '../model';
import { isSuggested, taskGlyph } from '../page-model';
import type { Campaign, TaskIndexRow } from '../types';
import { actionErrorText } from './action-error';
import { OwnerCell } from './CampaignParts';

const STATUS_NAME: Readonly<Record<string, string>> = {
  suggested: 'Suggested',
  backlog: 'Backlog',
  todo: 'To do',
  doing: 'In progress',
  review: 'In review',
  done: 'Done',
  canceled: 'Canceled',
  cancelled: 'Canceled',
};

function TaskRow({
  campaign,
  task,
  editable,
}: {
  campaign: Campaign;
  task: TaskIndexRow;
  editable: boolean;
}) {
  const peek = usePeek();
  // Accepting and opening a task are Tasks calls: Tasks off, neither is offered (PL7).
  const tasksOn = usePluginEnabled('tasks');
  const accept = useMutation({
    mutationFn: () => acceptCampaignTask(campaign.key, task.task_key),
    onError: (error) => {
      notify({ title: actionErrorText(error) });
    },
  });
  const suggested = isSuggested(task);
  const done = task.status === 'done' || task.status === 'canceled' || task.status === 'cancelled';
  return (
    <li className="flex min-w-0 items-center gap-2.5 border-t border-line py-2 first:border-t-0">
      <StatusGlyph
        status={taskGlyph(task.status)}
        label={STATUS_NAME[task.status] ?? task.status}
        size={14}
      />
      <span className={`min-w-0 flex-1 truncate ${done ? 'text-fg-3 line-through' : ''}`}>
        {tasksOn ? (
          <EntityChip refId={task.task_key} title={task.title} />
        ) : (
          <span>{`${task.task_key} ${task.title}`}</span>
        )}
        {suggested ? <span className="text-fg-3"> · suggested, not yet accepted</span> : null}
      </span>
      {task.owner ? <OwnerCell owner={task.owner} /> : null}
      <span className="min-w-[70px] text-right text-[12px] text-fg-3">
        {task.due_date ? formatDay(task.due_date) : ''}
      </span>
      {suggested && tasksOn ? (
        <>
          {editable ? (
            <Button
              size="sm"
              disabled={accept.isPending}
              aria-label={`Accept ${task.title}`}
              onClick={() => {
                accept.mutate();
              }}
            >
              Accept
            </Button>
          ) : null}
          <Button
            size="sm"
            variant="ghost"
            aria-label={`Open ${task.title}`}
            onClick={() => {
              void peek.open(task.task_key);
            }}
          >
            Open
          </Button>
        </>
      ) : null}
    </li>
  );
}

/**
 * The tasks section of the work tab (mockup `cpWork`): the campaign's task index rows (status,
 * title chip, owner, due), suggested ones with Accept and Open, and the input that adds a task
 * for this campaign. The index fills asynchronously; the page watches the task topic (R2).
 */
export function TasksSection({ campaign, editable }: { campaign: Campaign; editable: boolean }) {
  const id = useId();
  const tasksOn = usePluginEnabled('tasks');
  const tasks = useQuery(tasksQuery(campaign.key));
  const [title, setTitle] = useState('');
  const [problem, setProblem] = useState<string>();
  const add = useMutation({
    mutationFn: (text: string) => addTask(campaign.key, { title: text, mode: 'create' }),
    onSuccess: () => {
      setTitle('');
    },
    onError: (error) => {
      if (toApiError(error).status === 403) notify({ title: actionErrorText(error) });
      setProblem(actionErrorText(error));
    },
  });
  const submit = (): void => {
    setProblem(undefined);
    if (title.trim() === '') {
      setProblem('Give the task a title.');
      return;
    }
    add.mutate(title.trim());
  };
  const rows = tasks.data ?? [];
  return (
    <section aria-labelledby={`${id}-h`} className="flex flex-col gap-2.5">
      <div className="flex items-center gap-2">
        <h3 id={`${id}-h`} className="text-[13px] font-semibold">
          Tasks
        </h3>
        {tasks.data ? <span className="text-fg-3">{rows.length}</span> : null}
      </div>
      <div className="rounded-lg border border-line bg-surface px-3.5 py-1.5">
        {tasks.isPending ? (
          <p role="status" className="py-4 text-center text-sm text-fg-3">
            Loading tasks…
          </p>
        ) : tasks.isError ? (
          <div role="alert" className="flex flex-col items-start gap-2 py-3 text-sm text-bad-ink">
            Could not load the tasks.
            <Button
              size="sm"
              onClick={() => {
                void tasks.refetch();
              }}
            >
              Try again
            </Button>
          </div>
        ) : rows.length === 0 ? (
          <p className="py-6 text-center text-sm text-fg-3">No tasks yet.</p>
        ) : (
          <ul aria-label="Campaign tasks">
            {rows.map((t) => (
              <TaskRow key={t.task_key} campaign={campaign} task={t} editable={editable} />
            ))}
          </ul>
        )}
      </div>
      {editable && tasksOn ? (
        <form
          className="flex gap-2"
          onSubmit={(event) => {
            event.preventDefault();
            submit();
          }}
        >
          <Input
            id={`${id}-new`}
            aria-label="New task for this campaign"
            className="flex-1"
            value={title}
            placeholder="New task for this campaign"
            aria-invalid={problem ? true : undefined}
            onChange={(event) => {
              setTitle(event.target.value);
              setProblem(undefined);
            }}
          />
          <Button type="submit" disabled={add.isPending}>
            <Icon icon={Plus} size={14} />
            Add task
          </Button>
        </form>
      ) : null}
      {problem ? (
        <p role="alert" className="text-[12.5px] text-bad-ink">
          {problem}
        </p>
      ) : null}
    </section>
  );
}
