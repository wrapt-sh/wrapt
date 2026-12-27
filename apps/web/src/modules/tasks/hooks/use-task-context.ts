import { useNavigate, useRouterState } from '@tanstack/react-router';
import { useEffect } from 'react';
import { useShortcut } from '@/shell/sdk';
import {
  readTaskContext,
  rememberPeekContext,
  takePeekContext,
  taskContextPosition,
  writeTaskContext,
  type TaskContextLayout,
} from '../model/task-context';
import { taskKeyboardTarget } from './use-task-navigation';

/** The task page scope the J/K and arrow bindings belong to (not the peek). */
export const TASK_PAGE_SCOPE = 'route:tasks.task';

/** The `?ctx=` snapshot id of the current location. */
export function useTaskContextId(): string | undefined {
  return useRouterState({
    select: (s) => {
      const ctx = (s.location.search as { ctx?: unknown }).ctx;
      return typeof ctx === 'string' ? ctx : undefined;
    },
  });
}

/**
 * Position and previous/next for the open task in the list it came from. `position` is null (the
 * header hides "n / total" and disables the arrows) without a `ctx` or when the key is not in it.
 */
export function useTaskContext(key: string, ctxId: string | undefined, bindKeys = true) {
  const navigate = useNavigate();
  const context = readTaskContext(ctxId);
  const found = taskContextPosition(context, key);
  const go = (target: string | null) => {
    if (!target || !ctxId) return;
    void navigate({ to: '/tasks/$key', params: { key: target }, search: { ctx: ctxId } });
  };
  const goPrev = () => {
    go(found?.prevKey ?? null);
  };
  const goNext = () => {
    go(found?.nextKey ?? null);
  };
  const enabled = () => bindKeys && found !== null && taskKeyboardTarget();
  const common = { scope: TASK_PAGE_SCOPE, group: 'Tasks', when: enabled } as const;
  useShortcut({
    ...common,
    id: 'tasks.page-next',
    keys: 'j',
    label: 'Next task in list',
    run: goNext,
  });
  useShortcut({
    ...common,
    id: 'tasks.page-previous',
    keys: 'k',
    label: 'Previous task in list',
    run: goPrev,
  });
  useShortcut({
    ...common,
    id: 'tasks.page-down',
    keys: 'down',
    label: 'Next task in list (arrow)',
    run: goNext,
  });
  useShortcut({
    ...common,
    id: 'tasks.page-up',
    keys: 'up',
    label: 'Previous task in list (arrow)',
    run: goPrev,
  });
  return {
    position: found?.position ?? null,
    total: found?.total ?? null,
    label: context?.label ?? null,
    prevKey: found?.prevKey ?? null,
    nextKey: found?.nextKey ?? null,
    goPrev,
    goNext,
  };
}

/**
 * For a list or board: opens a task's full page and remembers the key order displayed right now
 * (loaded extra pages and regrouping included, because `keys` is read at open time).
 */
export function useOpenTaskInContext(
  keys: readonly string[],
  layout: TaskContextLayout,
  label: string,
) {
  const navigate = useNavigate();
  return (key: string) => {
    const ctx = writeTaskContext({ keys: [...keys], layout, label });
    void navigate({ to: '/tasks/$key', params: { key }, ...(ctx ? { search: { ctx } } : {}) });
  };
}

/**
 * For a list or board with a peek: opening a task in the drawer also snapshots the displayed key
 * order, so the drawer's "Open full page" lands on a page that knows its list (`useAdoptPeekContext`).
 */
export function useOpenPeekInContext<T extends { key: string }>(
  keys: readonly string[],
  layout: TaskContextLayout,
  label: string,
  onOpen: ((task: T) => void) | undefined,
): ((task: T) => void) | undefined {
  if (!onOpen) return undefined;
  return (task) => {
    const ctx = writeTaskContext({ keys: [...keys], layout, label });
    if (ctx) rememberPeekContext(task.key, ctx);
    onOpen(task);
  };
}

/** The task page: with no `?ctx=`, claim the list the drawer was opened from and put it in the URL. */
export function useAdoptPeekContext(key: string): void {
  const navigate = useNavigate();
  const ctxId = useTaskContextId();
  useEffect(() => {
    if (ctxId) return;
    const id = takePeekContext(key);
    if (id)
      void navigate({ to: '/tasks/$key', params: { key }, search: { ctx: id }, replace: true });
  }, [ctxId, key, navigate]);
}
