import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { usePeek, useShortcut, useShortcutScope } from '@/shell/sdk';
import type { TaskSummary } from '../types';

export function taskKeyboardTarget() {
  return !document.activeElement?.closest('button,[role="menu"],[role="listbox"],[role="option"]');
}

export function useTaskNavigation(
  rows: readonly TaskSummary[],
  layout: 'board' | 'list',
  virtual = false,
  onStep?: (key: string) => void,
  singleKeyShortcuts?: () => boolean,
  rowIds?: readonly string[],
) {
  const [selection, setSelection] = useState<{ key: string; rowId: string } | null>();
  const identities = rowIds ?? rows.map((row) => row.key);
  const selectedRow = selection ? identities.indexOf(selection.rowId) : -1;
  const activeIndex =
    selection === null
      ? -1
      : selectedRow >= 0
        ? selectedRow
        : Math.max(
            0,
            rows.findIndex((row) => row.key === selection?.key),
          );
  const activeKey = rows[activeIndex]?.key;
  const activeRowId = identities[activeIndex];
  const pendingFocus = useRef(false);
  const peek = usePeek();
  const previousPeek = useRef(peek.ref);
  const id = (key: string) => {
    const rowId = identities.includes(key)
      ? key
      : key === activeKey
        ? activeRowId
        : identities[rows.findIndex((row) => row.key === key)];
    return `task-${layout}-${rowId ?? key}`;
  };
  const focusActive = () => {
    requestAnimationFrame(() => {
      document
        .getElementById(virtual ? 'task-list' : activeKey ? id(activeKey) : `task-${layout}`)
        ?.focus({ preventScroll: true });
    });
  };
  useEffect(() => {
    const closed = previousPeek.current;
    previousPeek.current = peek.ref;
    if (!closed || peek.ref || closed !== activeKey) return;
    // Resolve by task key at focus time: a live move can replace the invoking occurrence.
    const frame = requestAnimationFrame(() => {
      const container = document.getElementById(`task-${layout}`);
      if (virtual) {
        container?.focus();
        return;
      }
      // The shell already restores a connected invoker. Keep that exact label occurrence.
      const focused =
        document.activeElement?.closest<HTMLElement>('[data-task-key]') ??
        (document.activeElement?.getAttribute('role') === 'row'
          ? document.activeElement.querySelector<HTMLElement>('[data-task-key]')
          : null);
      if (focused?.dataset.taskKey === closed && container?.contains(focused)) return;
      const task = Array.from(
        container?.querySelectorAll<HTMLElement>('[data-task-key]') ?? [],
      ).find((element) => element.dataset.taskKey === closed);
      const target = layout === 'list' ? task?.closest<HTMLElement>('[role="row"]') : task;
      target?.focus();
    });
    return () => {
      cancelAnimationFrame(frame);
    };
  }, [peek.ref, activeKey, layout, virtual]);
  useLayoutEffect(() => {
    if (!pendingFocus.current) return;
    pendingFocus.current = false;
    const target = document.getElementById(
      virtual ? 'task-list' : activeKey ? id(activeKey) : `task-${layout}`,
    );
    target?.focus({ preventScroll: virtual });
  });
  const step = (delta: number) => {
    const position = activeIndex;
    const nextIndex = Math.max(0, Math.min(rows.length - 1, position + delta));
    const next = rows[nextIndex];
    if (!next) return;
    pendingFocus.current = true;
    setSelection({ key: next.key, rowId: identities[nextIndex] ?? next.key });
    onStep?.(identities[nextIndex] ?? next.key);
    if (activeRowId === identities[nextIndex]) focusActive();
  };
  const clear = () => {
    pendingFocus.current = true;
    setSelection(null);
  };
  useShortcutScope('list:tasks');
  useShortcut({
    id: 'tasks.next',
    keys: 'j',
    scope: 'list:tasks',
    group: 'Tasks',
    label: 'Next task',
    when: taskKeyboardTarget,
    run: () => {
      step(1);
    },
  });
  useShortcut({
    id: 'tasks.previous',
    keys: 'k',
    scope: 'list:tasks',
    group: 'Tasks',
    label: 'Previous task',
    when: taskKeyboardTarget,
    run: () => {
      step(-1);
    },
  });
  useShortcut({
    id: 'tasks.down',
    keys: 'down',
    scope: 'list:tasks',
    group: 'Tasks',
    label: 'Next task (arrow)',
    when: () => taskKeyboardTarget() && (singleKeyShortcuts?.() ?? true),
    run: () => {
      step(1);
    },
  });
  useShortcut({
    id: 'tasks.up',
    keys: 'up',
    scope: 'list:tasks',
    group: 'Tasks',
    label: 'Previous task (arrow)',
    when: () => taskKeyboardTarget() && (singleKeyShortcuts?.() ?? true),
    run: () => {
      step(-1);
    },
  });
  useShortcut({
    id: 'tasks.clear-active',
    keys: 'esc',
    scope: 'list:tasks',
    group: 'Tasks',
    label: 'Clear active task',
    when: () => Boolean(activeKey) && taskKeyboardTarget(),
    run: clear,
  });
  return {
    activeKey,
    activeRowId,
    id,
    focusActive,
    activate: (key: string, rowId?: string) => {
      setSelection({
        key,
        rowId: rowId ?? identities[rows.findIndex((row) => row.key === key)] ?? key,
      });
    },
  };
}

export type TaskNavigation = ReturnType<typeof useTaskNavigation>;
