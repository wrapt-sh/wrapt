import {
  Menu,
  MenuContent,
  MenuItem,
  MenuSeparator,
  MenuSub,
  MenuSubContent,
  MenuSubTrigger,
  type KanbanItemContextMenu,
} from '@wrapt/ui';
import { useQueryClient } from '@tanstack/react-query';
import { Link, useNavigate } from '@tanstack/react-router';
import {
  ArrowDown,
  ArrowUp,
  Bell,
  Copy,
  CopyPlus,
  ExternalLink,
  Link2,
  Maximize2,
  PanelRight,
  Plus,
  Star,
  Trash2,
} from 'lucide-react';
import { useState } from 'react';
import { notify, usePeopleLookup } from '@/shell/sdk';
import { taskQuery } from '../api';
import type { NewTaskLink, OpenNewTask } from '../hooks/new-task-link';
import { useFavourites, useTaskActions, useTaskSubscribed } from '../hooks/use-task-actions';
import { useTaskPropertyPatch } from '../hooks/use-task-property-patch';
import {
  copyAsMarkdown,
  copyAsPrompt,
  copyBranchName,
  copyId,
  copyTitle,
  copyTitleAsHtmlLink,
  copyTitleAsLink,
  taskUrl,
} from '../model/copy';
import type { Person } from '../model/people';
import { TASK_SHORTCUTS } from '../model/task-shortcuts';
import type { Task, TaskSummary } from '../types';
import { DeleteTaskDialog } from './DeleteTaskDialog';
import {
  AssigneeList,
  PriorityPicker,
  PROPERTY_HINTS,
  PROPERTY_ICONS,
  propertyLabel,
  StatusPicker,
  TagsPicker,
  TypePicker,
  ViewerDuePicker,
  type ApplyProperty,
  type TaskProperty,
} from './pickers';
import { TaskPickerDialog } from './TaskPickerDialog';

/** The order group: shown only in a manual order (a status group with manual sorting). */
export interface TaskOrderControls {
  canMoveUp: boolean;
  canMoveDown: boolean;
  onMoveUp: () => void;
  onMoveDown: () => void;
}

export interface TaskContextMenuProps {
  task: TaskSummary;
  /** The open state and anchor from the Kanban slot, or the row's own state. */
  menu: Pick<KanbanItemContextMenu, 'open' | 'onOpenChange' | 'anchor'>;
  viewer: Person;
  /** The loaded rows; people on them show their names in the assignee list at once. */
  rows?: readonly TaskSummary[] | undefined;
  onOpen?: ((task: TaskSummary) => void) | undefined;
  /** Opens the full page carrying the list the task was opened from (its position and arrows). */
  openFullPage?: ((key: string) => void) | undefined;
  onNewTask: OpenNewTask;
  manual?: boolean | undefined;
  order?: TaskOrderControls | undefined;
}

/** The properties, in menu order. */
const PROPERTIES: readonly TaskProperty[] = [
  'Status',
  'Priority',
  'Assignee',
  'Due',
  'Tags',
  'Type',
];

type MarkKind = 'parent_of' | 'subtask_of' | 'related' | 'blocked_by' | 'blocking' | 'duplicate_of';
type Actions = ReturnType<typeof useTaskActions>;

/** The "Mark as" items: the label, and what picking the other task does (plan directions). */
type MarkDefinition = {
  label: string;
  run: (actions: Actions, task: TaskSummary, other: TaskSummary) => Promise<unknown>;
};
const MARKS: Record<MarkKind, MarkDefinition> = {
  parent_of: {
    label: 'Parent of...',
    run: (actions, task, other) => actions.setParent(other.key, task.key),
  },
  subtask_of: {
    label: 'Sub-task of...',
    run: (actions, task, other) => actions.setParent(task.key, other.key),
  },
  related: {
    label: 'Related to...',
    run: (actions, _task, other) => actions.relate('relates_to', other.key, 'from'),
  },
  blocked_by: {
    label: 'Blocked by...',
    run: (actions, _task, other) => actions.relate('blocks', other.key, 'to'),
  },
  blocking: {
    label: 'Blocking...',
    run: (actions, _task, other) => actions.relate('blocks', other.key, 'from'),
  },
  duplicate_of: {
    label: 'Duplicate of...',
    run: (actions, _task, other) => actions.relate('duplicate_of', other.key, 'from'),
  },
};
const MARK_ORDER: readonly MarkKind[] = [
  'parent_of',
  'subtask_of',
  'related',
  'blocked_by',
  'blocking',
  'duplicate_of',
];

type Pending = { kind: 'delete' } | { kind: 'mark'; mark: MarkKind };

const withHint = (hint: string | undefined) => (hint ? { hint } : {});

/**
 * The task context menu of board cards and list rows (right-click, ContextMenu, Shift+F10). Only
 * the open menu mounts its hooks and queries: a board shows hundreds of cards, and a closed one
 * costs one state hook. The dialogs it opens (delete, mark as) outlive the menu.
 */
export function TaskContextMenu(props: TaskContextMenuProps) {
  const { task, menu } = props;
  const [pending, setPending] = useState<Pending | null>(null);
  const [announcement, setAnnouncement] = useState({ text: '', revision: 0 });
  const [touched, setTouched] = useState(false);
  if (menu.open && !touched) setTouched(true);
  return (
    <>
      {menu.open && (
        <TaskContextMenuBody
          {...props}
          onPending={setPending}
          onAnnounce={(text) => {
            setAnnouncement((previous) => ({ text, revision: previous.revision + 1 }));
          }}
        />
      )}
      {touched && (
        <p role="status" aria-live="polite" className="sr-only">
          <span key={announcement.revision}>{announcement.text}</span>
        </p>
      )}
      {pending?.kind === 'delete' && (
        <DeleteTaskDialog
          task={task}
          onClose={() => {
            setPending(null);
          }}
        />
      )}
      {pending?.kind === 'mark' && (
        <MarkAsDialog
          task={task}
          mark={pending.mark}
          onClose={() => {
            setPending(null);
          }}
        />
      )}
    </>
  );
}

function MarkAsDialog({
  task,
  mark,
  onClose,
}: {
  task: TaskSummary;
  mark: MarkKind;
  onClose: () => void;
}) {
  const actions = useTaskActions(task);
  const [busy, setBusy] = useState(false);
  const definition = MARKS[mark];
  return (
    <TaskPickerDialog
      title={`Mark ${task.key} as ${definition.label.replace('...', '').toLowerCase()}`}
      exclude={task.key}
      selected={undefined}
      disabled={busy}
      onClose={onClose}
      onSelect={(other) => {
        setBusy(true);
        void definition.run(actions, task, other).then(onClose);
      }}
    >
      {null}
    </TaskPickerDialog>
  );
}

function PropertySub({
  property,
  task,
  viewer,
  rows,
  apply,
  closeMenu,
}: {
  property: TaskProperty;
  task: TaskSummary;
  viewer: Person;
  rows: readonly TaskSummary[];
  apply: ApplyProperty;
  closeMenu: () => void;
}) {
  const [open, setOpen] = useState(false);
  const label = propertyLabel(property);
  // A pick applies and closes the whole menu; Tags toggles one by one and stays open.
  const onApply: ApplyProperty = (fields, body) => {
    if (body) apply(fields, body);
    else apply(fields);
    if (property !== 'Tags') closeMenu();
  };
  const common = {
    onApply,
    focusOnOpen: true,
    onBack: () => {
      setOpen(false);
    },
  };
  return (
    <MenuSub open={open} onOpenChange={setOpen}>
      <MenuSubTrigger
        icon={PROPERTY_ICONS[property]}
        aria-haspopup="dialog"
        {...withHint(PROPERTY_HINTS[property])}
      >
        {label}
      </MenuSubTrigger>
      {/* A filter field and a list box are not menu items: the popup is a dialog, not a menu (axe aria-required-children). */}
      <MenuSubContent role="dialog" aria-label={label} className="w-56 p-0">
        {property === 'Status' && <StatusPicker task={task} {...common} />}
        {property === 'Priority' && <PriorityPicker task={task} {...common} />}
        {property === 'Assignee' && (
          <AssigneeList
            task={task}
            viewer={viewer}
            knownPeople={rows.flatMap((row) => (row.assignee_id ? [{ id: row.assignee_id }] : []))}
            {...common}
          />
        )}
        {property === 'Due' && <ViewerDuePicker task={task} {...common} />}
        {property === 'Tags' && <TagsPicker task={task} {...common} />}
        {property === 'Type' && <TypePicker task={task} {...common} />}
      </MenuSubContent>
    </MenuSub>
  );
}

function TaskContextMenuBody({
  task,
  menu,
  viewer,
  rows = [],
  onOpen,
  openFullPage,
  onNewTask,
  manual,
  order,
  onPending,
  onAnnounce,
}: TaskContextMenuProps & {
  onPending: (pending: Pending) => void;
  onAnnounce: (text: string) => void;
}) {
  const client = useQueryClient();
  const navigate = useNavigate();
  const actions = useTaskActions(task);
  const { apply } = useTaskPropertyPatch(task);
  const favourites = useFavourites();
  const subscribed = useTaskSubscribed(task.key, true);
  const { people } = usePeopleLookup([task.assignee_id]);
  const isFavourite = favourites.has(task.key);
  const url = taskUrl(task.key, window.location.origin);
  const closeMenu = () => {
    menu.onOpenChange(false);
  };
  const copy = async (what: string, text: string, html?: string) => {
    const result = await actions.copyText(text, html);
    onAnnounce(result === 'Copied' ? `Copied ${what}` : result);
  };
  // The list rows are summaries: Markdown and the prompt want the description, so read the task.
  const copyFull = async (what: string, build: (task: Task | TaskSummary) => string) => {
    let full: Task | TaskSummary = task;
    try {
      full = await client.query({ ...taskQuery(task.key), staleTime: 'static' });
    } catch {
      // The summary still makes a useful copy.
    }
    await copy(what, build(full));
  };
  const related = (parent?: string, link?: NewTaskLink) => {
    const prefill = {
      type: task.type,
      ...(parent ? { parent } : {}),
    };
    if (link) onNewTask(prefill, link);
    else onNewTask(prefill);
  };
  const makeCopy = async () => {
    const created = await actions.createCopy();
    if (!created) return;
    notify({ title: `Created ${created.key}`, description: created.title });
    if (onOpen) onOpen(created);
    else void navigate({ to: '/tasks/$key', params: { key: created.key } });
  };
  return (
    <Menu open onOpenChange={menu.onOpenChange}>
      <MenuContent
        aria-label={`${task.key} actions`}
        className="min-w-56"
        {...(menu.anchor ? { anchor: menu.anchor } : {})}
      >
        {PROPERTIES.map((property) => (
          <PropertySub
            key={property}
            property={property}
            task={task}
            viewer={viewer}
            rows={rows}
            apply={apply}
            closeMenu={closeMenu}
          />
        ))}
        <MenuSeparator />
        <MenuSub>
          <MenuSubTrigger icon={Plus}>Create related</MenuSubTrigger>
          <MenuSubContent>
            <MenuItem
              onClick={() => {
                related();
              }}
            >
              New task
            </MenuItem>
            <MenuItem
              onClick={() => {
                related(task.key);
              }}
            >
              New sub-task
            </MenuItem>
            <MenuItem
              onClick={() => {
                related(undefined, { kind: 'parent', from: task });
              }}
            >
              New parent task
            </MenuItem>
            <MenuItem
              onClick={() => {
                related(undefined, { kind: 'blocked', from: task });
              }}
            >
              New blocked task
            </MenuItem>
            <MenuItem
              onClick={() => {
                related(undefined, { kind: 'blocking', from: task });
              }}
            >
              New blocking task
            </MenuItem>
          </MenuSubContent>
        </MenuSub>
        <MenuSub>
          <MenuSubTrigger icon={Link2}>Mark as</MenuSubTrigger>
          <MenuSubContent>
            {MARK_ORDER.map((mark) => (
              <MenuItem
                key={mark}
                onClick={() => {
                  onPending({ kind: 'mark', mark });
                }}
              >
                {MARKS[mark].label}
              </MenuItem>
            ))}
          </MenuSubContent>
        </MenuSub>
        <MenuSub>
          <MenuSubTrigger icon={Copy}>Copy</MenuSubTrigger>
          <MenuSubContent>
            <MenuItem
              hint={TASK_SHORTCUTS.copyId.hint}
              onClick={() => {
                void copy('ID', copyId(task));
              }}
            >
              Copy ID
            </MenuItem>
            <MenuItem
              onClick={() => {
                void copy('URL', url);
              }}
            >
              Copy URL
            </MenuItem>
            <MenuItem
              onClick={() => {
                void copy('title', copyTitle(task));
              }}
            >
              Copy title
            </MenuItem>
            <MenuItem
              onClick={() => {
                void copy(
                  'title as link',
                  copyTitleAsLink(task, url),
                  copyTitleAsHtmlLink(task, url),
                );
              }}
            >
              Copy title as link
            </MenuItem>
            <MenuItem
              onClick={() => {
                void copyFull('as Markdown', (full) =>
                  copyAsMarkdown(full, url, {
                    assignee: task.assignee_id
                      ? people.get(task.assignee_id)?.display_name
                      : undefined,
                  }),
                );
              }}
            >
              Copy as Markdown
            </MenuItem>
            <MenuItem
              hint={TASK_SHORTCUTS.copyBranch.hint}
              onClick={() => {
                void copy('git branch name', copyBranchName(task));
              }}
            >
              Copy git branch name
            </MenuItem>
            <MenuItem
              onClick={() => {
                void copyFull('as prompt', (full) => copyAsPrompt(full, url));
              }}
            >
              Copy as prompt for an agent
            </MenuItem>
          </MenuSubContent>
        </MenuSub>
        <MenuSeparator />
        <MenuItem
          icon={PanelRight}
          render={<Link to="/tasks/$key" params={{ key: task.key }} aria-label="Open" />}
          onClick={(event) => {
            if (
              onOpen &&
              event.button === 0 &&
              !event.metaKey &&
              !event.ctrlKey &&
              !event.shiftKey &&
              !event.altKey
            ) {
              event.preventDefault();
              onOpen(task);
            }
          }}
        >
          Open
        </MenuItem>
        <MenuItem
          icon={Maximize2}
          render={<Link to="/tasks/$key" params={{ key: task.key }} aria-label="Open full page" />}
          onClick={(event) => {
            if (
              openFullPage &&
              event.button === 0 &&
              !event.metaKey &&
              !event.ctrlKey &&
              !event.shiftKey &&
              !event.altKey
            ) {
              event.preventDefault();
              openFullPage(task.key);
            }
          }}
        >
          Open full page
        </MenuItem>
        <MenuItem
          icon={CopyPlus}
          onClick={() => {
            void makeCopy();
          }}
        >
          Make a copy...
        </MenuItem>
        <MenuItem
          icon={ExternalLink}
          render={
            <Link
              to="/tasks/$key"
              params={{ key: task.key }}
              target="_blank"
              rel="noopener noreferrer"
            />
          }
        >
          Open in a new tab
        </MenuItem>
        <MenuSeparator />
        <MenuItem
          icon={Star}
          hint={TASK_SHORTCUTS.favourite.hint}
          keys="Alt+F"
          onClick={() => {
            void actions.toggleFavourite().then((next) => {
              if (next !== undefined)
                onAnnounce(
                  next ? `Added ${task.key} to favourites` : `Removed ${task.key} from favourites`,
                );
            });
          }}
        >
          {isFavourite ? 'Remove from favourites' : 'Favourite'}
        </MenuItem>
        <MenuItem
          icon={Bell}
          hint={TASK_SHORTCUTS.subscribe.hint}
          keys="Shift+S"
          onClick={() => {
            void actions.toggleSubscribed(subscribed ?? false).then((next) => {
              if (next !== undefined)
                onAnnounce(next ? `Subscribed to ${task.key}` : `Unsubscribed from ${task.key}`);
            });
          }}
        >
          {subscribed === true ? 'Unsubscribe' : 'Subscribe'}
        </MenuItem>
        <MenuSeparator />
        <MenuItem
          icon={Trash2}
          hint={TASK_SHORTCUTS.remove.hint}
          className="text-bad-ink data-highlighted:text-bad-ink [&>[data-slot=icon]]:text-bad-ink"
          onClick={() => {
            onPending({ kind: 'delete' });
          }}
        >
          Delete
        </MenuItem>
        {manual && order && (
          <>
            <MenuSeparator />
            <MenuItem icon={ArrowUp} disabled={!order.canMoveUp} onClick={order.onMoveUp}>
              Move up
            </MenuItem>
            <MenuItem icon={ArrowDown} disabled={!order.canMoveDown} onClick={order.onMoveDown}>
              Move down
            </MenuItem>
          </>
        )}
      </MenuContent>
    </Menu>
  );
}
