import { newIdempotencyKey, toApiError, unwrap } from '@wrapt/api-client/query';
import { useQuery, useQueryClient, type QueryClient } from '@tanstack/react-query';
import { useCallback, useEffect, useMemo, useRef } from 'react';
import { notify } from '@/shell/sdk';
import {
  addRelation,
  createTask,
  deleteTask,
  favouriteTask,
  favouritesQuery,
  invalidateTasks,
  patchTask,
  subscribe,
  taskQuery,
  unfavouriteTask,
  unsubscribe,
} from '../api';
import { makeCopyBody } from '../model/copy';
import type { Task, TaskSummary } from '../types';

export type RelationAction = 'blocks' | 'relates_to' | 'duplicate_of';
/** `from`: this task is the source. `to`: the other task is the source and this one the target. */
export type RelationDirection = 'from' | 'to';
/** How a freshly created task attaches to the task the menu was opened on. */
export type LinkPlan = { kind: 'parent' } | { kind: 'blocked' } | { kind: 'blocking' };

/** The task exists but the follow-up link failed; `retry` repeats only that link. */
export class LinkFailed extends Error {
  readonly createdKey: string;
  readonly retry: () => Promise<void>;
  constructor(createdKey: string, retry: () => Promise<void>, cause: unknown) {
    super(`${createdKey} was created but could not be linked`, { cause });
    this.name = 'LinkFailed';
    this.createdKey = createdKey;
    this.retry = retry;
  }
}

export const COPY_FAILED = 'Could not copy to the clipboard.';

function detail(error: unknown): string | undefined {
  const api = toApiError(error);
  return api.problem?.detail ?? api.message;
}

function report(title: string, error: unknown): void {
  const description = detail(error);
  notify({ title, ...(description ? { description } : {}) });
}

/** Writes `text`, and `html` too when the browser can; resolves the announcement to speak. */
async function writeClipboard(text: string, html?: string): Promise<string> {
  try {
    if (html !== undefined && typeof ClipboardItem !== 'undefined') {
      await navigator.clipboard.write([
        new ClipboardItem({
          'text/plain': new Blob([text], { type: 'text/plain' }),
          'text/html': new Blob([html], { type: 'text/html' }),
        }),
      ]);
    } else {
      await navigator.clipboard.writeText(text);
    }
    return 'Copied';
  } catch {
    return COPY_FAILED;
  }
}

async function run<T>(title: string, action: () => Promise<T>): Promise<T | undefined> {
  try {
    return await action();
  } catch (error) {
    report(title, error);
    return undefined;
  }
}

/**
 * Flips a task's favourite state and resolves the new one. The write's invalidation reaches no
 * observer while a menu is closed, so a second toggle would read the old list: store the new one.
 */
async function toggleFavouriteOf(client: QueryClient, key: string): Promise<boolean> {
  const { keys } = await client.query({ ...favouritesQuery(), staleTime: 'static' });
  const next = !keys.includes(key);
  await (next ? favouriteTask(key) : unfavouriteTask(key));
  client.setQueryData(favouritesQuery().queryKey, {
    keys: next ? [...keys, key] : keys.filter((k) => k !== key),
  });
  return next;
}

/** The favourite toggle of one task by key (the task page's star); failures toast like the menu's. */
export function useToggleFavourite(key: string): () => Promise<boolean | undefined> {
  const client = useQueryClient();
  return useCallback(
    () => run('Could not change the favourite', () => toggleFavouriteOf(client, key)),
    [client, key],
  );
}

/**
 * Context-menu actions for one task. The functions are stable for the task's key; failures are
 * reported through a toast and resolve `undefined`, except `linkAfterCreate`, which throws
 * `LinkFailed` so the caller can offer a retry.
 */
export function useTaskActions(task: TaskSummary) {
  const client = useQueryClient();
  const latest = useRef(task);
  useEffect(() => {
    latest.current = task;
  }, [task]);
  const key = task.key;
  return useMemo(() => {
    const relate = async (kind: RelationAction, otherKey: string, direction: RelationDirection) => {
      const [source, target] = direction === 'from' ? [key, otherKey] : [otherKey, key];
      const relation = await addRelation(source, { kind, target });
      await invalidateTasks([key, otherKey]);
      return relation;
    };
    const setParent = async (childKey: string, parentKey: string | null) => {
      const oldParent = childKey === key ? latest.current.parent : undefined;
      unwrap(await patchTask(childKey, { parent: parentKey }, newIdempotencyKey()));
      await invalidateTasks([
        childKey,
        ...(parentKey ? [parentKey] : []),
        ...(oldParent ? [oldParent] : []),
      ]);
    };
    const link = (created: Task, plan: LinkPlan): (() => Promise<void>) => {
      switch (plan.kind) {
        case 'parent':
          return () => setParent(key, created.key);
        case 'blocked':
          return async () => {
            await relate('blocks', created.key, 'from');
          };
        case 'blocking':
          return async () => {
            await relate('blocks', created.key, 'to');
          };
      }
    };
    return {
      copyText: writeClipboard,
      relate: (kind: RelationAction, otherKey: string, direction: RelationDirection) =>
        run('Could not add the relation', () => relate(kind, otherKey, direction)),
      setParent: (childKey: string, parentKey: string | null) =>
        run('Could not change the parent', async () => {
          await setParent(childKey, parentKey);
          return true;
        }),
      remove: async () =>
        (await run('Could not delete the task', async () => {
          await deleteTask(key);
          return true;
        })) ?? false,
      /** Resolves the new favourite state, or `undefined` on failure. */
      toggleFavourite: () =>
        run('Could not change the favourite', () => toggleFavouriteOf(client, key)),
      /** Resolves the new subscription state, or `undefined` on failure. */
      toggleSubscribed: (current: boolean) =>
        run('Could not change the subscription', async () => {
          await (current ? unsubscribe(key) : subscribe(key));
          return !current;
        }),
      createCopy: () =>
        run('Could not copy the task', async () => {
          // Rows are summaries; the copy needs the description, so read the full task if needed.
          const cached = client.getQueryData<Task | TaskSummary>(taskQuery(key).queryKey);
          const full =
            cached && 'description_md' in cached ? cached : await client.query(taskQuery(key));
          const body = makeCopyBody(full);
          const copy = await createTask(body, newIdempotencyKey());
          await invalidateTasks([key, ...(copy.parent ? [copy.parent] : [])]);
          return copy;
        }),
      /** Never creates a task. Throws `LinkFailed` with a `retry` for the one failed link call. */
      linkAfterCreate: async (created: Task, plan: LinkPlan): Promise<void> => {
        const retry = link(created, plan);
        try {
          await retry();
        } catch (error) {
          throw new LinkFailed(created.key, retry, error);
        }
      },
    };
  }, [client, key]);
}

/** The caller's favourite task keys. */
export function useFavourites(): ReadonlySet<string> {
  const { data } = useQuery(favouritesQuery());
  return useMemo(() => new Set(data?.keys ?? []), [data]);
}

/** `Task.subscribed` for a task; the list rows do not carry it, so the detail is read on demand. */
export function useTaskSubscribed(key: string, enabled: boolean): boolean | undefined {
  const { data } = useQuery({ ...taskQuery(key), enabled, select: (task) => task.subscribed });
  return data;
}
