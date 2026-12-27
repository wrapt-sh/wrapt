import { useQuery } from '@tanstack/react-query';
import { useEffect, useMemo } from 'react';
import {
  listQueryOptions,
  moduleRequest,
  useCurrentUser,
  useProjectSlug,
  type Suggestion,
  type SuggestionSourceProps,
} from '@/shell/sdk';
import { taskListQuery } from '../api';
import type { TaskSummary } from '../types';

/**
 * Home's "Suggested for you" source of Tasks (plan E9, HL4): the person's open tasks due today or
 * overdue that have no open thread of theirs yet, "Start a thread on <task>". The open threads come
 * from Threads' list over HTTP (the `-api` contract, as Loops reads the thread options); when that
 * read fails the source throws rather than suggest a task someone is already working on. Headless.
 */
const RANK = 0;
const LIMIT = 50;
const THREAD_LIMIT = 200;

const dueTasksQuery = (today: string) =>
  taskListQuery({
    filter: {
      and: [
        { field: 'assignee', op: 'eq', value: '@me' },
        { field: 'due', op: 'lte', value: today },
        { field: 'status_category', op: 'in', value: ['backlog', 'unstarted', 'started'] },
      ],
    },
    sort: [{ field: 'due', dir: 'asc' }],
    limit: LIMIT,
  });

interface OpenThreads {
  items: { task?: { ref: string } | null }[];
}

/**
 * `['tasks', 'list', 'threads', {scope: 'home-open', owner, project}]`: the person's open threads,
 * by task. In collection `threads`, so a thread started or finished refetches it and its card comes
 * and goes; the rows are summaries (`partialRows`), as Threads' own lists hold them.
 */
const openThreadsQuery = (owner: string, project: string | undefined) =>
  listQueryOptions<OpenThreads>({
    module: 'tasks',
    collection: 'threads',
    partialRows: true,
    params: { scope: 'home-open', owner, ...(project === undefined ? {} : { project }) },
    fetch: (signal) =>
      moduleRequest<OpenThreads>('GET', '/api/v1/threads', {
        query: { group: 'open', owner, limit: THREAD_LIMIT, project },
        signal,
      }),
  });

export function taskCards(
  tasks: readonly TaskSummary[],
  threads: OpenThreads,
  today: string,
): Suggestion[] {
  const taken = new Set(threads.items.flatMap((t) => (t.task ? [t.task.ref] : [])));
  const out: Suggestion[] = [];
  for (const task of tasks) {
    if (!task.due_date || task.due_date > today || taken.has(task.key)) continue;
    out.push({
      id: task.key,
      module: 'tasks',
      ref: task.key,
      reason: task.due_date === today ? 'due today' : 'overdue',
      title: `Start a thread on ${task.title}`,
      short: `Start on ${task.key}`,
      verb: 'Start a thread',
      rank: RANK,
      prefill: { mode: 'thread', text: '', pills: [{ ref: task.key, title: task.title }] },
    });
  }
  return out;
}

export default function TasksSuggestions({ report, today }: SuggestionSourceProps) {
  const project = useProjectSlug();
  const me = useCurrentUser().id;
  const tasks = useQuery({ ...dueTasksQuery(today), throwOnError: true });
  const threads = useQuery({ ...openThreadsQuery(me, project), throwOnError: true });
  const rows = tasks.data && 'items' in tasks.data ? tasks.data.items : undefined;
  const open = threads.data;
  const cards = useMemo(
    () => (rows && open ? taskCards(rows, open, today) : undefined),
    [rows, open, today],
  );
  useEffect(() => {
    if (cards) report(cards);
  }, [cards, report]);
  return null;
}
