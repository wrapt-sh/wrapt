import { worldToScreen } from '@wrapt/board-engine';
import { Button, Icon } from '@wrapt/ui';
import { MessageSquare, X } from 'lucide-react';
import { Suspense, useEffect, useMemo, useRef } from 'react';
import {
  ActivityStream,
  useCommentThreads,
  useResolveThread,
  type CommentAnchor,
} from '@/shell/sdk';
import type { BoardUi } from '../board-ui';
import { useCell } from '../frames/useFrames';
import { useStoreChange } from '../store-hooks';
import { useBoardUiState } from '../ui-hooks';
import { itemRect } from './jump';
import { activeThread, canUseComments, closeThread, openThread } from './panel-state';
import {
  anchorWorldPoint,
  buildPins,
  commentAnchorFor,
  pinById,
  pinWorldPoint,
  stackIndexes,
  visiblePins,
} from './pin-model';

const POPOVER_WIDTH = 300;
const POPOVER_MAX_HEIGHT = 380;
/** The step between the pins of threads that share an item or a point. */
const PIN_STACK = 44;

/**
 * Item pins and the thread popover (BRD-FR-39, mockup `.bd-cpin`, `.bd-thread`): one pin per open
 * anchored thread at its item's top-right corner or its point, with the thread's comment count;
 * a click opens that thread beside the pin (the list, a composer, Resolve and Reopen); threads that
 * share an item each keep their own pin, and everything the popover shows or does is for the one
 * thread picked, by its root comment. Resolved threads have no pin, and one whose item was deleted
 * has none either, but opens from the Comments list in a popover docked in the canvas. Drawn in screen space so pins keep their size at every zoom. A click of the
 * comment tool, the item menu's Comment and the style toolbar's Comment arrive as a comment
 * request and open a new thread at the item or the point. Viewers have comments off.
 */
export function CommentPins({
  ui,
  boardKey,
  boardRole,
}: {
  ui: BoardUi;
  boardKey: string;
  boardRole: string | undefined;
}) {
  const allowed = canUseComments(boardRole);
  const request = useCell(ui.commentRequest);
  useEffect(() => {
    if (request === null) return;
    if (allowed) openThread(commentAnchorFor(request));
    ui.commentRequest.set(null);
  }, [request, allowed, ui]);
  if (!allowed) return null;
  return <PinsLayer ui={ui} boardKey={boardKey} />;
}

function PinsLayer({ ui, boardKey }: { ui: BoardUi; boardKey: string }) {
  const store = ui.session.store;
  useStoreChange(store, 'doc');
  useStoreChange(store, 'viewport');
  const { threads } = useCommentThreads(boardKey);
  const active = useCell(activeThread);
  const { size } = useBoardUiState(ui);
  const all = useMemo(() => buildPins(threads), [threads]);
  const viewport = store.viewport;
  const rectOf = (id: string) => itemRect(ui, id);
  const visible = visiblePins(all);
  const stack = stackIndexes(visible);
  const pins = visible.flatMap((pin) => {
    const at = pinWorldPoint(pin, rectOf);
    return at === null ? [] : [{ pin, screen: worldToScreen(viewport, at) }];
  });
  const activeAt = active === null ? null : anchorWorldPoint(active.anchor, rectOf);
  // An item thread whose item is gone has no place on the canvas: its popover is docked instead.
  const deleted = active !== null && 'item' in active.anchor && activeAt === null;
  const activePin = active?.rootId == null ? undefined : pinById(all, active.rootId);
  const activeScreen = activeAt === null ? null : worldToScreen(viewport, activeAt);
  return (
    <div
      data-slot="comment-pins"
      className="pointer-events-none! absolute inset-0 z-[9] overflow-hidden"
    >
      {pins.map(({ pin, screen }) => (
        <button
          key={pin.id}
          type="button"
          data-bd-ui=""
          data-slot="comment-pin"
          aria-label={`Comment thread, ${String(pin.count)} ${pin.count === 1 ? 'comment' : 'comments'}`}
          className="pointer-events-auto absolute p-0"
          style={{
            left: screen.x + (stack.get(pin.id) ?? 0) * PIN_STACK,
            top: screen.y - 28,
          }}
          onClick={() => {
            if (active?.rootId === pin.id) closeThread();
            else openThread(pin.anchor, pin.id);
          }}
        >
          <span className="inline-flex h-7 items-center gap-1 rounded-[14px_14px_14px_3px] bg-accent px-[9px] text-xs text-on-primary shadow-sm">
            <Icon icon={MessageSquare} size={13} />
            <b className="font-semibold">{pin.count}</b>
          </span>
        </button>
      ))}
      {active !== null && (
        <ThreadPopover
          key={active.rootId ?? 'new'}
          boardKey={boardKey}
          anchor={active.anchor}
          rootId={active.rootId}
          resolved={activePin?.resolved ?? false}
          deleted={deleted}
          left={
            activeScreen === null
              ? Math.max(8, (size.width - POPOVER_WIDTH) / 2)
              : Math.max(8, Math.min(activeScreen.x + 14, size.width - POPOVER_WIDTH - 8))
          }
          top={
            activeScreen === null
              ? 72
              : Math.max(8, Math.min(activeScreen.y, size.height - POPOVER_MAX_HEIGHT - 8))
          }
        />
      )}
    </div>
  );
}

function ThreadPopover({
  boardKey,
  anchor,
  rootId,
  resolved,
  deleted,
  left,
  top,
}: {
  boardKey: string;
  anchor: CommentAnchor;
  /** The thread's root comment; null for a thread that is not created yet. */
  rootId: string | null;
  resolved: boolean;
  /** The thread's item is no longer on the board. */
  deleted: boolean;
  left: number;
  top: number;
}) {
  const resolve = useResolveThread(boardKey);
  const popover = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const node = popover.current;
    if (!node) return;
    const onKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') closeThread();
    };
    node.addEventListener('keydown', onKeyDown);
    return () => {
      node.removeEventListener('keydown', onKeyDown);
    };
  }, []);
  let title = 'item' in anchor ? 'On an item' : 'On the board';
  if (deleted) title = 'On a deleted item';
  return (
    <div
      ref={popover}
      data-bd-ui=""
      data-slot="comment-thread"
      role="dialog"
      aria-label="Comment thread"
      className="pointer-events-auto absolute flex flex-col rounded-[10px] border border-line bg-surface shadow-md"
      style={{ left, top, width: POPOVER_WIDTH, maxHeight: POPOVER_MAX_HEIGHT }}
    >
      <div className="flex flex-none items-center gap-1 border-b border-line py-2 pr-2 pl-3 text-[12.5px]">
        <b className="flex-1 font-semibold text-fg">{title}</b>
        {rootId !== null && (
          <Button
            variant="ghost"
            size="sm"
            className="h-6 px-2 text-fg-2"
            disabled={resolve.isPending}
            onClick={() => {
              resolve.mutate(
                { id: rootId, resolved: !resolved },
                {
                  onSuccess: () => {
                    if (!resolved) closeThread();
                  },
                },
              );
            }}
          >
            {resolved ? 'Reopen' : 'Resolve'}
          </Button>
        )}
        <Button
          variant="ghost"
          size="icon-sm"
          className="size-6 min-w-0 text-fg-3"
          aria-label="Close thread"
          onClick={closeThread}
        >
          <Icon icon={X} size={14} />
        </Button>
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto px-3 py-2.5">
        <Suspense
          fallback={
            <p role="status" className="py-2 text-sm text-fg-2">
              Loading comments…
            </p>
          }
        >
          <ActivityStream
            subject={boardKey}
            variant="thread"
            anchor={anchor}
            rootId={rootId}
            onThreadCreated={(id) => {
              // The first comment made the thread: from now on it is this root's thread.
              if (activeThread.get()?.rootId === null) openThread(anchor, id);
            }}
          />
        </Suspense>
      </div>
    </div>
  );
}
