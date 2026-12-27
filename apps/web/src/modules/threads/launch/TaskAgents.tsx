import { Button, Icon, buttonVariants } from '@wrapt/ui';
import { useInfiniteQuery, useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { ChevronDown, GitBranch, SlidersHorizontal } from 'lucide-react';
import { useId, useRef, useState } from 'react';
import { EntityLink, registerClearHook, useWriteState, type TaskExtraProps } from '@/shell/sdk';
import { optionsQuery, taskThreadsQuery, useLaunchAvailability } from '../api';
import { ThreadStateGlyph } from '../components/ThreadStateGlyph';
import { agentName, pillLabel, startedText } from '../format';
import { MachineChip, ModelChip } from '../new-thread/chips';
import type { ProjectOption } from '../new-thread/draft';
import type { ThreadOptions, ThreadSummary } from '../types';
import { LaunchNotice } from './LaunchNotice';
import { useThreadLaunch, type LaunchChip } from './use-thread-launch';

/** The rows a closed list shows; a list with one more than this shows all of them. */
const SHOWN = 3;
/** The chips of the box. Everything else takes the server's default (plan D6). */
const CHIPS: readonly LaunchChip[] = ['model', 'machine'];
/** Unsent words per task, for the session, so closing the drawer does not lose them. */
const unsent = new Map<string, string>();
registerClearHook(() => {
  unsent.clear();
});
const MORE =
  'inline-flex h-6.5 items-center gap-1 self-start rounded-md px-1.5 text-[12.5px] text-fg-2 hover:bg-hover hover:text-fg';

/** The task's threads, newest first, read in pages. */
function useTaskThreads(taskKey: string) {
  const pages = useInfiniteQuery(taskThreadsQuery(taskKey));
  return {
    threads: pages.data?.pages.flatMap((page) => page.items) ?? [],
    /** Every page is read, so the count is the total. */
    complete: pages.data !== undefined && !pages.hasNextPage,
    loading: pages.isFetchingNextPage,
    failed: pages.isError,
    retry: () => {
      void (pages.isFetchNextPageError ? pages.fetchNextPage() : pages.refetch());
    },
    more: pages.hasNextPage
      ? () => {
          void pages.fetchNextPage();
        }
      : undefined,
  };
}

function ThreadRow({ thread }: { thread: ThreadSummary }) {
  return (
    <li className="flex items-center gap-2.5 py-1.75 pr-2 pl-3">
      <ThreadStateGlyph thread={thread} showDone />
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="truncate text-sm leading-4.25 text-fg-3">
          {agentName(thread.agent)} · {pillLabel(thread)} ·{' '}
          <time dateTime={thread.created_at}>{startedText(thread.created_at)}</time>
        </span>
        <EntityLink refId={thread.key} className="truncate text-md leading-4.5 text-fg">
          {thread.title}
        </EntityLink>
      </span>
      {/* The ref route: the thread may be in another project than the current one. */}
      <Link
        to="/r/$"
        params={{ _splat: thread.key }}
        search={{}}
        preload={false}
        className={buttonVariants({ size: 'sm' })}
      >
        Open {thread.key}
      </Link>
    </li>
  );
}

/** The repositories a thread checks out: every one of the project's, so there is nothing to pick. */
function RepoChip({ repos }: { repos: ProjectOption['repos'] }) {
  const [first] = repos;
  if (!first) return null;
  const names = repos.map((r) => r.repo).join(', ');
  return (
    <span
      className="inline-flex h-7 min-w-0 items-center gap-1.5 px-1.5 text-sm text-fg-2"
      title={`The thread checks out ${names}`}
    >
      <Icon icon={GitBranch} size={13} className="flex-none text-fg-3" />
      <span className="sr-only">The thread checks out</span>
      <span className="truncate font-mono text-[11.5px]">{first.repo.split('/').at(-1)}</span>
      {repos.length > 1 ? <span className="text-fg-3">+{repos.length - 1}</span> : null}
    </span>
  );
}

function AgentField({
  taskKey,
  taskTitle,
  taskProject,
  options,
}: TaskExtraProps & { options: ThreadOptions }) {
  const [text, setText] = useState(() => unsent.get(taskKey) ?? '');
  const type = (next: string) => {
    unsent.set(taskKey, next);
    setText(next);
  };
  const [started, setStarted] = useState('');
  const area = useRef<HTMLTextAreaElement>(null);
  const write = useWriteState();
  const launch = useThreadLaunch({
    options,
    box: { text, task: { ref: taskKey, title: taskTitle }, context: [] },
    chips: CHIPS,
    inProject: taskProject,
    stays: true,
    // The person stays on the task: the new thread is the first row above.
    onStarted: (thread) => {
      type('');
      setStarted(`Started ${thread.key}`);
      area.current?.focus();
    },
  });
  const { pending, failure, note } = launch;
  const label = `Ask an agent to work on ${taskKey}`;
  const send = () => {
    setStarted('');
    launch.send();
  };
  return (
    <div>
      <textarea
        ref={area}
        rows={2}
        aria-label={label}
        placeholder={`${label}…`}
        readOnly={pending}
        value={text}
        className="block field-sizing-content max-h-50 min-h-13.5 w-full resize-none bg-transparent px-3 pt-2.5 text-[13.5px] leading-5 text-fg outline-none placeholder:text-fg-3 max-md:text-[16px]"
        onChange={(event) => {
          type(event.target.value);
        }}
        onKeyDown={(event) => {
          if (event.nativeEvent.isComposing || event.key !== 'Enter' || event.shiftKey) return;
          event.preventDefault();
          // An empty field is sent by the button only, so Enter starts no thread by accident.
          if (text.trim() !== '' && !write.disabled) send();
        }}
      />
      <div className="flex min-w-0 flex-wrap items-center gap-0.5 pt-1 pr-2 pb-2 pl-1.5">
        <fieldset disabled={pending} className="contents">
          <ModelChip {...launch.chip('model')} side="bottom" />
          <MachineChip
            {...launch.chip('machine')}
            side="bottom"
            compact
            nameOnly
            open={launch.machineOpen}
            onOpenChange={launch.setMachineOpen}
          />
        </fieldset>
        <RepoChip repos={launch.project?.repos ?? []} />
        <span className="ml-auto flex items-center gap-1">
          <Button
            size="icon-sm"
            variant="ghost"
            aria-label="More options in Threads"
            title="Plan first, files, skills, branch: open in Threads"
            onClick={launch.openInThreads}
          >
            <Icon icon={SlidersHorizontal} size={14} />
          </Button>
          <Button
            size="sm"
            variant="primary"
            disabled={pending || write.disabled}
            title={write.label ?? undefined}
            onClick={send}
          >
            {pending ? 'Starting…' : 'Start thread'}
          </Button>
        </span>
      </div>
      {failure || note ? (
        <div className="px-3 pb-2.5">
          <LaunchNotice failure={failure} note={note} onOpenInThreads={launch.openInThreads} />
        </div>
      ) : null}
      <p role="status" className="sr-only">
        {started}
      </p>
    </div>
  );
}

/**
 * The agents of a task (PRD-01 TSK-FR-44; mockup `tvAgents`): its threads as rows, then the field
 * that starts another one without leaving the task. It starts what Home's *Start a thread* starts
 * (`useThreadLaunch`), with the task linked and in the task's own project. Where that project offers
 * no start (`useLaunchAvailability`) only the rows show, and nothing without rows.
 */
export function TaskAgents({ taskKey, taskType, taskTitle, taskProject }: TaskExtraProps) {
  const heading = useId();
  const availability = useLaunchAvailability(taskProject);
  const options = useQuery(optionsQuery()).data;
  const list = useTaskThreads(taskKey);
  const [all, setAll] = useState(false);
  const { threads, complete } = list;
  const pending = !availability.available && availability.pending === true;
  const retry = availability.available ? undefined : availability.retry;
  if (!availability.available && !pending && !retry && threads.length === 0 && !list.failed)
    return null;
  const cut = !all && (threads.length > SHOWN + 1 || (threads.length > SHOWN && !complete));
  const shown = cut ? threads.slice(0, SHOWN) : threads;
  return (
    <section aria-labelledby={heading} className="flex min-w-0 flex-col gap-1.5">
      <div className="flex min-h-6 items-center gap-2">
        <h3 id={heading} className="text-md font-semibold">
          Agent threads
        </h3>
        {complete && threads.length > 0 ? (
          <span className="text-sm text-fg-3 tabular-nums">{threads.length}</span>
        ) : null}
      </div>
      <div className="divide-y divide-line rounded-[10px] border border-line-2 bg-surface has-[textarea:focus]:border-accent">
        {list.failed ? (
          <p role="alert" className="flex items-center gap-2 px-3 py-2 text-sm text-fg-2">
            Could not read the threads.
            <Button size="sm" onClick={list.retry}>
              Retry
            </Button>
          </p>
        ) : null}
        {shown.length > 0 ? (
          <ul aria-label="Threads on this task" className="divide-y divide-line">
            {shown.map((thread) => (
              <ThreadRow key={thread.key} thread={thread} />
            ))}
          </ul>
        ) : null}
        {cut || list.more ? (
          <div className="flex px-1.5 py-0.5">
            <button
              type="button"
              className={MORE}
              disabled={list.loading}
              onClick={() => {
                if (cut) setAll(true);
                else list.more?.();
              }}
            >
              {cut && complete ? `Show ${String(threads.length - SHOWN)} more` : 'Show more'}
              <Icon icon={ChevronDown} size={12} />
            </button>
          </div>
        ) : null}
        {availability.available && options ? (
          <AgentField
            taskKey={taskKey}
            taskType={taskType}
            taskTitle={taskTitle}
            taskProject={taskProject}
            options={options}
          />
        ) : pending ? (
          <div
            role="status"
            aria-label="Loading agents"
            className="m-3 h-18 animate-pulse rounded-md bg-sunken motion-reduce:animate-none"
          />
        ) : retry ? (
          <p role="alert" className="flex items-center gap-2 px-3 py-2 text-sm text-fg-2">
            {availability.reason}
            <Button size="sm" onClick={retry}>
              Retry
            </Button>
          </p>
        ) : null}
      </div>
    </section>
  );
}
