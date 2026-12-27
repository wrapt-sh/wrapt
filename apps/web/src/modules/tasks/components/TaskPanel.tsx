import { listRows, toApiError } from '@wrapt/api-client/query';
import { Button, DrawerTitle, Icon, Pill, cn } from '@wrapt/ui';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Link, useRouteContext } from '@tanstack/react-router';
import { Lock } from 'lucide-react';
import { Suspense, useRef, useState, type ReactNode } from 'react';
import {
  ActivityStream,
  PeekActionsSlot,
  useCommand,
  useFillViewport,
  usePhoneLayout,
  useShortcutScope,
  type Command,
  type PatchFields,
  type PeekTitleProps,
  type ShortcutBinding,
} from '@/shell/sdk';
import { deleteTask, restoreTask, taskListQuery, typesQuery } from '../api';
import { useTaskCommand } from '../hooks/use-task-command';
import { isFullTask, useTaskPanel } from '../hooks/use-task-panel';
import { useNarrow } from '../hooks/use-narrow';
import { useTaskPatch } from '../hooks/use-task-patch';
import { branchName } from '../model/branch';
import { STATUSES, cancelReasonLabel, statusLabel } from '../model/status';
import type { Task, TaskPatch, TaskSummary } from '../types';
import { CloseSubtasksDialog } from './CloseSubtasksDialog';
import { TaskDescription } from './TaskDescription';
import { TaskAttachments } from './TaskAttachments';
import { TaskExtraAgents, TaskExtraSections } from './TaskExtras';
import { TaskDetails } from './TaskDetails';
import { TaskLinks } from './TaskLinks';
import { TaskLoading } from './TaskLoading';
import { TaskMade } from './TaskMade';
import { TaskPageHeader } from './TaskPageHeader';
import { TaskPropertiesSidebar } from './TaskPropertiesSidebar';
import type { TaskProperty } from './pickers';
import { TaskShortcut } from './TaskShortcut';
import { TaskTitle } from './TaskTitle';
import { TaskActions, TaskSubscribeButton } from './TaskActions';
import { AddRelationDialog } from './TaskRelations';
import { TaskSubtasks } from './TaskSubtasks';
import { TaskVisibility } from './TaskVisibility';
import { SuggestionPanel } from './SuggestionPanel';
import { taskCancellationReasons } from './task-cancellation';
import { useViewerZone } from '../hooks/use-viewer-zone';

export function TaskPanel({
  taskKey,
  compact = false,
  titleProps,
}: {
  taskKey: string;
  compact?: boolean;
  titleProps?: PeekTitleProps;
}) {
  const query = useTaskPanel(taskKey);
  const [deleted, setDeleted] = useState(false);
  const lifecycle = useTaskCommand();
  const deleting = lifecycle.isPending && !deleted;
  if (deleted)
    return (
      <section className="space-y-3 p-6">
        <PanelHeading titleProps={titleProps}>{taskKey} · deleted</PanelHeading>
        <p className="text-md text-fg-2">This task can be restored for 30 days after deletion.</p>
        <Button
          disabled={lifecycle.disabled}
          title={lifecycle.reason ?? undefined}
          onClick={() => {
            lifecycle.execute(
              (key) => restoreTask(taskKey, key),
              () => {
                setDeleted(false);
              },
            );
          }}
        >
          Restore task
        </Button>
        {lifecycle.detail && (
          <p role="alert" className="text-sm text-bad-ink">
            {lifecycle.detail}
          </p>
        )}
      </section>
    );
  if (query.error && !deleting) {
    const error = toApiError(query.error);
    // The shell's RefStateView is not in the SDK (it would close an import cycle through the
    // shell services); this keeps its state wording for a missing or unreadable task.
    return (
      <section className="space-y-3 p-6">
        <PanelHeading titleProps={titleProps}>
          {error.status === 404
            ? 'Not found'
            : error.status === 403
              ? `${taskKey} · no access`
              : 'Could not load task'}
        </PanelHeading>
        <p className="text-md text-fg-2">
          {error.status === 404
            ? 'There is nothing at this address.'
            : error.status === 403
              ? 'You can see that this exists, but not what it says.'
              : (error.problem?.detail ?? error.message)}
        </p>
        {error.status === 403 ? (
          <Button disabled>Request access</Button>
        ) : error.status !== 404 ? (
          <Button
            onClick={() => {
              void query.retry();
            }}
          >
            Retry
          </Button>
        ) : (
          <Link to="/" className="text-md underline">
            Go to Home
          </Link>
        )}
      </section>
    );
  }
  if (!query.data)
    return (
      <div className="space-y-4 p-6">
        {titleProps && <PanelHeading titleProps={titleProps}>{taskKey}</PanelHeading>}
        <TaskLoading />
        <TaskLoading label="Loading properties" className="h-40" />
        <TaskLoading label="Loading description" className="h-24" />
      </div>
    );
  return (
    <>
      {lifecycle.detail && (
        <p role="alert" className="px-6 text-sm text-bad-ink">
          {lifecycle.detail}
        </p>
      )}
      <LoadedPanel
        key={taskKey}
        task={query.data}
        compact={compact}
        {...(titleProps ? { titleProps } : {})}
        onDelete={() => {
          lifecycle.execute(
            (key) => deleteTask(taskKey, key),
            () => {
              setDeleted(true);
            },
          );
        }}
      />
    </>
  );
}

function LoadedPanel({
  task,
  compact,
  onDelete,
  titleProps,
}: {
  task: TaskSummary;
  compact: boolean;
  onDelete: () => void;
  titleProps?: PeekTitleProps;
}) {
  const { shell } = useRouteContext({ from: '__root__' });
  const viewer = shell.user;
  const zone = useViewerZone();
  const panel = useRef<HTMLDivElement>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const phone = usePhoneLayout();
  // The page ends where the window ends, so both columns scroll inside it (the drawer is as tall).
  useFillViewport(panel, '--task-h', { phone, min: phone ? 240 : 320 });
  const narrow = useNarrow(scroller);
  const acceptFiles = useRef<((files: File[]) => void) | null>(null);
  const openPicker = useRef<(() => void) | null>(null);
  // What the Links "+" menu opened: here, because Links moves on a narrow window.
  const [link, setLink] = useState<string | null>(null);
  const [relating, setRelating] = useState(false);
  const [property, setProperty] = useState<TaskProperty>();
  const [closeChildren, setCloseChildren] = useState<number>();
  const [announcement, setAnnouncement] = useState('');
  const types = useQuery(typesQuery());
  const client = useQueryClient();
  const patch = useTaskPatch(task, (committed, body) => {
    if (body.status !== 'done' || committed.status !== 'done') return;
    void client
      .query(
        taskListQuery({
          filter: {
            and: [
              { field: 'parent', op: 'eq', value: task.key },
              { field: 'status', op: 'not_in', value: ['done', 'canceled', 'suggested'] },
            ],
          },
          completed_window: 'all',
          include_total: true,
          limit: 1,
        }),
      )
      .then((page) => {
        const count = 'items' in page ? (page.total ?? page.items.length) : 0;
        if (count > 0) setCloseChildren(count);
      })
      .catch(() => {
        setAnnouncement('Could not check open sub-tasks.');
      });
  });
  const full = isFullTask(task) ? task : undefined;
  const type = types.data?.find((t) => t.key === task.type);
  const scope = compact ? 'overlay:peek' : 'route:tasks.task';
  useShortcutScope(scope, !compact);
  const disabled = patch.writeState.disabled;
  const pick = (next: TaskProperty) => {
    if (disabled) return;
    setProperty(next);
  };
  const apply = (fields: PatchFields<Task>, body?: TaskPatch) => {
    patch.mutate(fields, body ? { body: { ...body } } : undefined);
  };
  const copy = async (value: string) => {
    try {
      await navigator.clipboard.writeText(value);
      setAnnouncement(`Copied ${value}`);
    } catch {
      setAnnouncement('Could not copy to the clipboard.');
    }
  };
  const commands: Command[] = compact
    ? []
    : [
        {
          id: 'tasks.task-status',
          title: 'Set status…',
          group: 'This task',
          when: () => !disabled && task.status !== 'suggested',
          children: () =>
            STATUSES.filter((s) => s !== 'suggested').map((status) => ({
              id: `tasks.task-status-${status}`,
              title: statusLabel(status),
              ...(status === 'canceled'
                ? {
                    children: () =>
                      taskCancellationReasons(task).map((reason) => ({
                        id: `tasks.task-cancel-${reason}`,
                        title: cancelReasonLabel(reason),
                        run: () => {
                          apply({ status: 'canceled', cancel_reason: reason });
                        },
                      })),
                  }
                : {
                    run: () => {
                      apply({ status, cancel_reason: null });
                    },
                  }),
            })),
        },
        {
          id: 'tasks.task-assign-me',
          title: 'Assign to me',
          group: 'This task',
          when: () => !disabled,
          run: () => {
            apply({ assignee_id: viewer.id });
          },
        },
        {
          id: 'tasks.task-copy-key',
          title: 'Copy key',
          group: 'This task',
          run: () => copy(task.key),
        },
        {
          id: 'tasks.task-copy-branch',
          title: 'Copy branch name',
          group: 'This task',
          run: () => copy(branchName(task.key, task.title)),
        },
      ];
  useCommand(commands);
  const bindings = [
    ...(
      [
        ['s', 'Status'],
        ['p', 'Priority'],
        ['a', 'Assignee'],
        ['l', 'Tags'],
        ['t', 'Type'],
        ['d', 'Due'],
        ['shift+p', 'Parent'],
      ] as const
    ).map(([keys, label]) => ({
      id: `pick-${label}`,
      keys,
      label: `Set ${label.toLowerCase()}`,
      run: () => {
        pick(label);
      },
    })),
    {
      id: 'assign-me',
      keys: 'i',
      label: 'Assign to me',
      run: () => {
        apply({ assignee_id: viewer.id });
      },
    },
    {
      id: 'copy-key',
      keys: 'mod+.',
      label: 'Copy task key',
      run: (event: Parameters<ShortcutBinding['run']>[0]) => {
        void copy(event.shiftKey ? branchName(task.key, task.title) : task.key);
      },
    },
    {
      id: 'copy-branch',
      keys: 'mod+shift+.',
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
  ];
  const seen = client
    .getQueriesData({ queryKey: taskListQuery().queryKey.slice(0, 3) })
    .flatMap(([, data]) => {
      // The pickers need only people from task summaries, including infinite/grouped pages.
      return summaryRows(data);
    });
  const menu = full && (
    <TaskActions
      task={full}
      canDelete={full.created_by.user_id === viewer.id || viewer.role === 'admin'}
      onDelete={onDelete}
      onCopy={(value) => {
        void copy(value);
      }}
    />
  );
  const badges = (
    <>
      {full?.visibility === 'restricted' && <Icon icon={Lock} label="Restricted" size={14} />}
      {task.status === 'suggested' && <Pill>Suggested</Pill>}
      {task.blocked && <Pill>Blocked</Pill>}
      {full?.archived_at && <Pill>Archived</Pill>}
    </>
  );
  const badged =
    full?.visibility === 'restricted' ||
    task.status === 'suggested' ||
    task.blocked ||
    full?.archived_at;
  const title = (
    <div className="flex min-w-0 flex-col gap-2">
      {badged && (
        <div className="flex flex-wrap items-center gap-2 text-sm text-fg-2">{badges}</div>
      )}
      <TaskTitle
        title={task.title}
        large={!compact}
        {...(titleProps ? { titleProps } : {})}
        disabled={disabled}
        onSave={(next) => {
          apply({ title: next });
        }}
      />
    </div>
  );
  const properties = (
    <section aria-labelledby="task-properties-heading" className="min-w-0">
      <h3
        id="task-properties-heading"
        className="mb-1 flex min-h-5 items-center text-sm font-medium text-fg-3"
      >
        Properties
      </h3>
      <TaskPropertiesSidebar
        task={task}
        types={types.data ?? []}
        viewer={viewer}
        zone={zone}
        grid={narrow}
        disabled={disabled}
        onApply={apply}
        openProperty={property}
        onOpenProperty={setProperty}
        visibilityControl={full && <TaskVisibility task={full} viewerId={viewer.id} />}
      />
      {patch.writeState.label && (
        <p role="status" className="mt-2 text-sm text-fg-2">
          {patch.writeState.label}
        </p>
      )}
      {Object.entries(patch.errors)
        .filter(([pointer]) => !pointer.startsWith('/custom/'))
        .map(([pointer, message]) => (
          <p key={pointer} role="alert" className="mt-2 text-sm text-bad-ink">
            {message}
          </p>
        ))}
    </section>
  );
  const details =
    full && type ? (
      type.fields.some((field) => !field.archived_at) ? (
        <TaskDetails
          key={task.type}
          task={full}
          type={type}
          viewer={viewer}
          seen={seen.map((t) => t.assignee_id)}
          errors={patch.errors}
          disabled={disabled}
          onChange={(key, value) => {
            apply({ custom: { [key]: value } });
          }}
          rail
        />
      ) : null
    ) : types.error ? (
      <p role="alert">{types.error.message}</p>
    ) : (
      <TaskLoading label="Loading details" />
    );
  const links = (
    <TaskLinks
      task={task}
      source={full?.source}
      loaded={full !== undefined}
      canAttach={full !== undefined && full.attachments !== null}
      link={link}
      onLinkChange={setLink}
      onAttach={() => {
        openPicker.current?.();
      }}
      onRelate={() => {
        setRelating(true);
      }}
    />
  );
  const made = full ? (
    <TaskMade task={full} zone={zone} />
  ) : (
    <TaskLoading label="Loading created date" className="h-5 w-24" />
  );
  const subject = {
    taskKey: task.key,
    taskType: task.type,
    taskTitle: task.title,
    taskProject: task.project?.slug,
  };
  const main = (
    <>
      <section id="suggestion" aria-label="Suggestion" className="empty:hidden">
        {full ? (
          <SuggestionPanel task={full} viewer={viewer} />
        ) : (
          <TaskLoading label="Loading suggestion" />
        )}
      </section>
      {full ? (
        <TaskDescription task={full} />
      ) : (
        <section id="description" aria-label="Description">
          <h3 className="sr-only">Description</h3>
          <TaskLoading label="Loading description" className="h-24" />
        </section>
      )}
      {/* Threads is reached through its slot and the link graph only; Tasks never imports its code. */}
      <div id="threads" className="min-w-0 empty:hidden">
        <TaskExtraAgents {...subject} />
      </div>
      <TaskExtraSections {...subject} />
      <TaskSubtasks task={task} />
      {full?.attachments && (
        <div
          id="attachments"
          role="group"
          aria-label="Attachments"
          className="has-[h3]:block contents"
        >
          <TaskAttachments
            taskKey={task.key}
            attachments={full.attachments}
            viewer={viewer}
            resource={{
              onReady: (api) => {
                openPicker.current = api?.openPicker ?? null;
                acceptFiles.current = api?.accept ?? null;
              },
            }}
          />
        </div>
      )}
      <section
        id="activity"
        aria-label="Activity and comments"
        className="[&>section]:mt-0 [&>section]:border-0 [&>section]:pt-0"
      >
        <Suspense fallback={<TaskLoading label="Loading comments" className="h-24" />}>
          <ActivityStream
            subject={task.key}
            compact
            {...(full ? { headerActions: <TaskSubscribeButton task={full} /> } : {})}
            {...(full && full.attachments !== null
              ? {
                  onAttach: (files: File[]) => {
                    acceptFiles.current?.(files);
                  },
                }
              : {})}
          />
        </Suspense>
      </section>
    </>
  );
  // The page's work column is centred beside its rail; the drawer's is as wide as it can be.
  const column = narrow ? 'px-4' : compact ? 'px-6' : 'mx-auto w-full max-w-[808px] px-8';
  return (
    <div
      ref={panel}
      role="region"
      aria-label={`Task ${task.key}`}
      tabIndex={-1}
      className={cn('flex flex-col outline-none', compact ? 'min-h-0 flex-1' : 'h-(--task-h)')}
    >
      {bindings.map((binding) => (
        <TaskShortcut
          key={binding.id}
          {...binding}
          id={`panel-${compact ? 'peek' : 'page'}-${task.key}-${binding.id}`}
          scope={scope}
          when={() => !property && !closeChildren}
        />
      ))}
      {compact ? (
        <PeekActionsSlot>{menu}</PeekActionsSlot>
      ) : (
        <TaskPageHeader taskKey={task.key} title={task.title} menu={menu} />
      )}
      {/*
       * One scroll container, two columns (mockup `tvBody`): the rail is as tall as the container
       * and sticks to its top, so it stays in view and scrolls by itself only when it is longer.
       * The title, the rail's fields and the work never change their place in the tree, so a draft
       * survives a window that gets narrow. Links and the created line move below the work there.
       */}
      <div
        ref={scroller}
        data-page-scroll=""
        data-layout={narrow ? 'narrow' : 'rail'}
        className={cn(
          'min-h-0 flex-1 overflow-y-auto [container-type:size]',
          narrow
            ? 'flex flex-col gap-5 py-4'
            : cn(
                'grid grid-rows-[auto_1fr] items-start',
                compact ? 'grid-cols-[minmax(0,1fr)_264px]' : 'grid-cols-[minmax(0,1fr)_300px]',
              ),
        )}
      >
        <div className={cn('min-w-0', column, !narrow && (compact ? 'pt-6' : 'pt-8'))}>{title}</div>
        <div
          data-slot="task-rail"
          className={cn(
            'flex min-w-0 flex-col',
            narrow
              ? 'gap-4 px-4'
              : 'sticky top-0 col-start-2 row-span-2 row-start-1 h-[100cqh] gap-4 overflow-y-auto border-l border-line bg-sunken p-4',
          )}
        >
          {properties}
          <section
            id="details"
            aria-label="Details"
            className={cn('min-w-0 empty:hidden', RAIL_GROUP)}
          >
            {details}
          </section>
          {!narrow && (
            <>
              <div className={RAIL_GROUP}>{links}</div>
              <div className="mt-auto pt-3">{made}</div>
            </>
          )}
        </div>
        <div
          className={cn(
            'flex min-w-0 flex-col gap-6',
            column,
            !narrow && (compact ? 'pt-2.5 pb-7' : 'pt-3 pb-16'),
          )}
        >
          {main}
        </div>
        {narrow && (
          <div className="flex flex-col gap-4 px-4 pb-2">
            <div className={RAIL_GROUP}>{links}</div>
            {made}
          </div>
        )}
      </div>
      <p role="status" aria-live="polite" className="sr-only">
        {announcement}
      </p>
      {relating && (
        <AddRelationDialog
          taskKey={task.key}
          onClose={() => {
            setRelating(false);
          }}
        />
      )}
      {closeChildren !== undefined && (
        <CloseSubtasksDialog
          taskKey={task.key}
          count={closeChildren}
          onClose={() => {
            setCloseChildren(undefined);
          }}
        />
      )}
    </div>
  );
}

/** A group of the rail after the first: a hairline above it. */
const RAIL_GROUP = 'border-t border-line pt-4';

function summaryRows(data: unknown): TaskSummary[] {
  return listRows(data).filter(
    (row): row is TaskSummary =>
      typeof row === 'object' && row !== null && 'key' in row && 'assignee_id' in row,
  );
}
function PanelHeading({
  titleProps,
  children,
}: {
  titleProps: PeekTitleProps | undefined;
  children: ReactNode;
}) {
  const className = 'text-[19px] leading-[1.3] font-semibold tracking-[-0.015em] outline-none';
  return titleProps ? (
    <DrawerTitle {...titleProps} className={className}>
      {children}
    </DrawerTitle>
  ) : (
    <h2 className={className}>{children}</h2>
  );
}
