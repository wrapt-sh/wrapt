import { Button, Kanban, Icon, type KanbanMove } from '@wrapt/ui';
import { Plus } from 'lucide-react';
import { useCallback, useEffect, useRef } from 'react';
import { usePhoneLayout, useWriteState } from '@/shell/sdk';
import { BOARD_STATUSES, statusLabel } from '../model/status';
import { useTaskRows, type GroupPaging } from '../hooks/use-task-rows';
import { useTaskMove } from '../hooks/use-task-move';
import { useTaskNavigation, type TaskNavigation } from '../hooks/use-task-navigation';
import { useOpenPeekInContext, useOpenTaskInContext } from '../hooks/use-task-context';
import { canReorder } from '../query/rank';
import type { Bucket } from '../query/buckets';
import type { TaskPage, TaskQueryRequest, TaskStatus, TaskSummary } from '../types';
import type { OpenNewTask } from '../hooks/new-task-link';
import { TaskCard, type TaskAppearance } from './TaskCard';
import { TaskStatusIcon } from './TaskStatus';
import { GroupLoadMore } from './GroupLoadMore';
import { TaskKeyboard } from './TaskKeyboard';
import { TaskContextMenu } from './TaskContextMenu';

export interface TaskResultsProps extends TaskAppearance {
  request: TaskQueryRequest;
  page: TaskPage;
  snapshot: TaskPage;
  order: string;
  onNewTask: OpenNewTask;
  onOpenList: (status: TaskStatus) => void;
  singleKeyShortcuts?: (() => boolean) | undefined;
}
type MoveHandler = ReturnType<typeof useTaskMove>['move'];

export default function TaskBoard({
  request,
  page,
  snapshot,
  order,
  singleKeyShortcuts,
  ...props
}: TaskResultsProps) {
  const { buckets, paging, observers } = useTaskRows(request, page, snapshot, order, props);
  const controllers = useRef(new Map<string, MoveHandler>());
  const register = useCallback((key: string, move?: MoveHandler) => {
    if (move) controllers.current.set(key, move);
    else controllers.current.delete(key);
  }, []);
  const rows = buckets.flatMap((b) => b.items);
  const visibleRows = BOARD_STATUSES.flatMap(
    (status) => buckets.find((b) => b.key === status)?.items.slice(0, 200) ?? [],
  );
  const openFullPage = useOpenTaskInContext(
    visibleRows.map((task) => task.key),
    'board',
    'Board',
  );
  const onOpen = useOpenPeekInContext(
    visibleRows.map((task) => task.key),
    'board',
    'Board',
    props.onOpen,
  );
  const navigation = useTaskNavigation(
    visibleRows,
    'board',
    false,
    undefined,
    singleKeyShortcuts,
    visibleRows.map((task) => `${task.status}:${task.key}`),
  );
  const active = visibleRows.find((task) => task.key === navigation.activeKey);
  const onMove = (move: KanbanMove) => {
    const forItem = (id: string | null | undefined) =>
      rows.find((row) => `${row.status}:${row.key}` === id);
    const task = forItem(move.itemId);
    if (!task) return;
    controllers.current.get(task.key)?.(
      move.to as TaskStatus,
      forItem(move.afterId),
      forItem(move.beforeId),
      canReorder('status', order),
    );
  };
  return (
    <>
      {observers}
      {active && (
        <TaskKeyboard
          key={active.key}
          task={active}
          rows={visibleRows}
          navigation={navigation}
          viewer={props.viewer}
          manual={canReorder('status', order)}
          onOpen={onOpen}
          openFullPage={openFullPage}
          singleKeyShortcuts={singleKeyShortcuts}
        />
      )}
      {rows.map((task) => (
        <MoveController key={task.key} task={task} register={register} />
      ))}
      <TaskBoardView
        {...props}
        onOpen={onOpen}
        openFullPage={openFullPage}
        buckets={buckets}
        paging={paging}
        manual={canReorder('status', order)}
        onMove={onMove}
        navigation={navigation}
      />
    </>
  );
}

function MoveController({
  task,
  register,
}: {
  task: TaskSummary;
  register: (key: string, move?: MoveHandler) => void;
}) {
  const { move } = useTaskMove(task);
  // Register once per rendered task; the hook's mutation targets this stable key.
  useEffect(() => {
    register(task.key, move);
    return () => {
      register(task.key);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [task.key, register]);
  return null;
}

export function TaskBoardView({
  buckets,
  paging,
  manual,
  onMove,
  onNewTask,
  onOpenList,
  navigation,
  openFullPage,
  ...appearance
}: TaskAppearance & {
  buckets: readonly Bucket[];
  paging: (key: string) => GroupPaging;
  manual: boolean;
  onMove: (move: KanbanMove) => void;
  onNewTask: OpenNewTask;
  onOpenList: (status: TaskStatus) => void;
  navigation?: TaskNavigation | undefined;
  openFullPage?: ((key: string) => void) | undefined;
}) {
  const writeState = useWriteState();
  const phone = usePhoneLayout();
  const rows = buckets.flatMap((bucket) => bucket.items);
  const columns = BOARD_STATUSES.map((status) => {
    const bucket = buckets.find((b) => b.key === status);
    return {
      id: status,
      label: statusLabel(status),
      count: bucket?.count ?? 0,
      items: (bucket?.items ?? [])
        .slice(0, 200)
        .map((task) => ({ id: `${status}:${task.key}`, task })),
    };
  });
  return (
    <fieldset
      id="task-board"
      tabIndex={-1}
      disabled={writeState.disabled}
      className="min-w-0 border-0 p-0"
      title={writeState.label ?? undefined}
    >
      <legend className="sr-only">Task board controls</legend>
      <Kanban
        columns={columns}
        aria-label="Task board"
        // Phone: the board scrolls sideways, one column per snap; cards get a touch menu button.
        className="max-md:auto-cols-[calc(100vw-48px)] max-md:snap-x max-md:snap-mandatory max-md:gap-2.5 max-md:px-3 max-md:overscroll-x-contain"
        columnClassName="bg-col max-md:snap-center"
        touchMenuTrigger={phone}
        disabled={writeState.disabled}
        itemLabel={(id) => columns.flatMap((c) => c.items).find((r) => r.id === id)?.task.key ?? id}
        columnLabel={(id) => statusLabel(id as TaskStatus)}
        canReorder={() => manual && !writeState.disabled}
        onMove={(move) => {
          if (!writeState.disabled) onMove(move);
        }}
        renderItem={({ task }) => <TaskCard task={task} {...appearance} navigation={navigation} />}
        itemClassName="cursor-default hover:bg-hover"
        renderItemContextMenu={({ task }, menu) => (
          <TaskContextMenu
            task={task}
            menu={menu}
            viewer={appearance.viewer}
            rows={rows}
            onOpen={appearance.onOpen}
            openFullPage={openFullPage}
            onNewTask={onNewTask}
            manual={manual}
            order={{
              canMoveUp: menu.canMoveUp,
              canMoveDown: menu.canMoveDown,
              onMoveUp: () => {
                menu.moveBy(-1);
              },
              onMoveDown: () => {
                menu.moveBy(1);
              },
            }}
          />
        )}
        renderColumnHeader={(column) => (
          <div className="flex h-7.5 items-center gap-2 px-1.5">
            <TaskStatusIcon status={column.id as TaskStatus} />
            <h2 className="flex h-7.5 flex-1 items-center gap-2 text-base font-medium">
              {column.label}{' '}
              <span className="font-mono text-2xs font-normal text-fg-2" aria-live="polite">
                {column.count}
              </span>
            </h2>
            <button
              type="button"
              className="inline-grid size-5.5 place-items-center rounded-[5px] text-fg-3 outline-offset-2 hover:bg-hover hover:text-fg focus-visible:outline-2 focus-visible:outline-accent"
              aria-label={`New task in ${column.label}`}
              disabled={writeState.disabled}
              title={writeState.label ?? undefined}
              onClick={() => {
                onNewTask({ status: column.id as TaskStatus });
              }}
            >
              <Icon icon={Plus} size={14} />
            </button>
          </div>
        )}
        renderColumnFooter={(column) => (
          <div className="space-y-2 text-sm text-fg-2">
            {column.items.length === 0 && (
              <p className="px-2 py-4 text-center text-fg-2">Drop a task here</p>
            )}
            {column.items.length >= 200 && (column.count ?? 0) > 200 ? (
              <>
                <p>Showing 200 of {column.count}</p>
                <Button
                  size="sm"
                  onClick={() => {
                    onOpenList(column.id as TaskStatus);
                  }}
                >
                  Open as list
                </Button>
              </>
            ) : (
              <GroupLoadMore paging={paging(column.id)} />
            )}
          </div>
        )}
      />
    </fieldset>
  );
}
