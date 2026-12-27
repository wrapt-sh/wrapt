import { useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { usePeek, type ShortcutBinding } from '@/shell/sdk';
import { taskQuery } from '../api';
import { useTaskActions } from '../hooks/use-task-actions';
import { useTaskMove } from '../hooks/use-task-move';
import { useTaskPropertyPatch } from '../hooks/use-task-property-patch';
import { taskKeyboardTarget, type TaskNavigation } from '../hooks/use-task-navigation';
import { branchName } from '../model/branch';
import type { Person } from '../model/people';
import { TASK_SHORTCUTS } from '../model/task-shortcuts';
import type { TaskSummary } from '../types';
import { DeleteTaskDialog } from './DeleteTaskDialog';
import { TaskPropertyPicker, type TaskProperty } from './TaskPropertyPicker';
import { TaskShortcut } from './TaskShortcut';

export function TaskKeyboard({
  task,
  rows,
  navigation,
  viewer,
  manual,
  onOpen,
  singleKeyShortcuts,
  openFullPage,
}: {
  task: TaskSummary;
  rows: readonly TaskSummary[];
  navigation: TaskNavigation;
  viewer: Person;
  manual: boolean;
  onOpen?: ((task: TaskSummary) => void) | undefined;
  singleKeyShortcuts?: (() => boolean) | undefined;
  /** Opens the full page and remembers the displayed list (use-task-context). */
  openFullPage?: ((key: string) => void) | undefined;
}) {
  const [property, setProperty] = useState<TaskProperty>();
  const [announcement, setAnnouncement] = useState({ text: '', revision: 0 });
  const peek = usePeek();
  const navigate = useNavigate();
  const [deleting, setDeleting] = useState(false);
  const client = useQueryClient();
  const actions = useTaskActions(task);
  const { patch, apply } = useTaskPropertyPatch(task);
  const move = useTaskMove(task);
  const say = (text: string) => {
    setAnnouncement((previous) => ({ text, revision: previous.revision + 1 }));
  };
  const reorder = (delta: number) => {
    if (!manual) {
      say('Reorder works in status groups with manual order');
      return;
    }
    if (patch.writeState.disabled) {
      say(patch.writeState.label ?? 'Cannot save');
      return;
    }
    const bucket = rows.filter((row) => row.status === task.status);
    const index = bucket.findIndex((row) => row.key === task.key);
    if (!bucket[index + delta]) return;
    move.move(
      task.status,
      delta > 0 ? bucket[index + 1] : bucket[index - 2],
      delta > 0 ? bucket[index + 2] : bucket[index - 1],
      true,
    );
    navigation.focusActive();
  };
  const copy = async (value: string) => {
    try {
      await navigator.clipboard.writeText(value);
      say(`Copied ${value}`);
    } catch {
      say('Could not copy to the clipboard.');
    }
  };
  const toggleFavourite = async () => {
    const next = await actions.toggleFavourite();
    if (next === undefined) return;
    say(next ? `Added ${task.key} to favourites` : `Removed ${task.key} from favourites`);
  };
  const toggleSubscribed = async () => {
    try {
      // The row is a summary without the subscription state: read it fresh, then toggle.
      const full = await client.query({ ...taskQuery(task.key), staleTime: 0 });
      const next = await actions.toggleSubscribed(full.subscribed);
      if (next === undefined) return;
      say(next ? `Subscribed to ${task.key}` : `Unsubscribed from ${task.key}`);
    } catch {
      say('Could not change the subscription');
    }
  };
  const bindings: { id: string; keys: string; label: string; run: ShortcutBinding['run'] }[] = [
    { id: 'open', keys: 'enter', label: 'Open task', run: () => onOpen?.(task) },
    {
      id: 'open-full-page',
      keys: 'mod+enter',
      label: 'Open task full page',
      run: () => {
        if (openFullPage) openFullPage(task.key);
        else void navigate({ to: '/tasks/$key', params: { key: task.key } });
      },
    },
    {
      id: 'peek',
      keys: 'space',
      label: 'Peek task',
      run: () => {
        const invoker = document.getElementById(navigation.id(task.key));
        void peek.open(task.key, { invoker });
      },
    },
    ...(
      [
        [TASK_SHORTCUTS.status.keys, 'Status'],
        [TASK_SHORTCUTS.priority.keys, 'Priority'],
        [TASK_SHORTCUTS.assignee.keys, 'Assignee'],
        [TASK_SHORTCUTS.tags.keys, 'Tags'],
        [TASK_SHORTCUTS.type.keys, 'Type'],
        [TASK_SHORTCUTS.due.keys, 'Due'],
        [TASK_SHORTCUTS.parent.keys, 'Parent'],
      ] as const
    ).map(([keys, label]) => ({
      id: `pick-${label.toLowerCase()}`,
      keys,
      label: `Set ${label.toLowerCase()}`,
      run: () => {
        if (!patch.writeState.disabled) setProperty(label);
      },
    })),
    {
      id: 'assign-me',
      keys: 'i',
      label: 'Assign to me',
      run: () => {
        patch.mutate({ assignee_id: viewer.id });
      },
    },
    // The shell matches punctuation by character, including shifted layouts.
    {
      id: 'copy-key',
      keys: TASK_SHORTCUTS.copyId.keys,
      label: 'Copy task key',
      run: (event) => {
        void copy(event.shiftKey ? branchName(task.key, task.title) : task.key);
      },
    },
    {
      id: 'copy-branch',
      keys: TASK_SHORTCUTS.copyBranch.keys,
      label: 'Copy branch name',
      run: () => {
        void copy(branchName(task.key, task.title));
      },
    },
    {
      id: 'copy-branch-shifted',
      keys: 'mod+>',
      label: 'Copy branch name (shifted period)',
      run: () => {
        void copy(branchName(task.key, task.title));
      },
    },
    {
      id: 'favourite',
      keys: TASK_SHORTCUTS.favourite.keys,
      label: 'Toggle favourite',
      run: () => {
        if (!patch.writeState.disabled) void toggleFavourite();
      },
    },
    {
      id: 'subscribe',
      keys: TASK_SHORTCUTS.subscribe.keys,
      label: 'Toggle subscription',
      run: () => {
        if (!patch.writeState.disabled) void toggleSubscribed();
      },
    },
    {
      id: 'delete',
      keys: TASK_SHORTCUTS.remove.keys,
      label: 'Delete task',
      run: () => {
        if (!patch.writeState.disabled) setDeleting(true);
      },
    },
    {
      id: 'move-up',
      keys: 'alt+up',
      label: 'Move task up',
      run: () => {
        reorder(-1);
      },
    },
    {
      id: 'move-down',
      keys: 'alt+down',
      label: 'Move task down',
      run: () => {
        reorder(1);
      },
    },
  ];
  return (
    <>
      {bindings.map((binding) => (
        <TaskShortcut
          key={binding.id}
          {...binding}
          when={() =>
            taskKeyboardTarget() && (binding.keys !== 'enter' || (singleKeyShortcuts?.() ?? true))
          }
        />
      ))}
      <p role="status" aria-live="polite" className="sr-only">
        <span key={announcement.revision}>{announcement.text}</span>
      </p>
      {property && (
        <TaskPropertyPicker
          property={property}
          task={task}
          viewer={viewer}
          rows={rows}
          onApply={apply}
          onClose={() => {
            setProperty(undefined);
            navigation.focusActive();
          }}
          returnFocus={() => document.getElementById(navigation.id(task.key))}
        />
      )}
      {deleting && (
        <DeleteTaskDialog
          task={task}
          onClose={() => {
            setDeleting(false);
            navigation.focusActive();
          }}
        />
      )}
    </>
  );
}
