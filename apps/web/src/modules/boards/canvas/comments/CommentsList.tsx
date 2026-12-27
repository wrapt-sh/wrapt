import { Button, Icon } from '@wrapt/ui';
import { ChevronLeft, X } from 'lucide-react';
import { Suspense, useState } from 'react';
import { ActivityStream, PersonAvatar, PersonName, useCommentThreads } from '@/shell/sdk';
import type { BoardUi } from '../board-ui';
import { useCell } from '../frames/useFrames';
import { jumpToPin } from './jump';
import {
  canUseComments,
  closeComments,
  commentsFilter,
  openThread,
  useCommentsOpen,
  type CommentsFilter,
} from './panel-state';
import { buildPins, filterPins, type Pin } from './pin-model';
import { COMMENTS_PANEL_WIDTH, useSidePanelInset } from '../side-panel';

const TABS: readonly { id: CommentsFilter; label: string }[] = [
  { id: 'open', label: 'Open' },
  { id: 'resolved', label: 'Resolved' },
];

/**
 * The board's comments (BRD-FR-39, mockup `.bd-cl`), opened by the header's "Comments" button: the
 * anchored threads with Open and Resolved tabs (a click brings the pin into view and opens its
 * thread), and the board-level thread as the "Board" entry. Viewers have comments off and never
 * see it.
 */
export function CommentsPanel({
  ui,
  boardKey,
  boardRole,
}: {
  ui: BoardUi;
  boardKey: string;
  boardRole: string | undefined;
}) {
  const open = useCommentsOpen();
  const filter = useCell(commentsFilter);
  const [board, setBoard] = useState(false);
  useSidePanelInset(open && canUseComments(boardRole) ? COMMENTS_PANEL_WIDTH : 0);
  if (!open || !canUseComments(boardRole)) return null;
  return (
    <aside
      data-bd-ui=""
      data-slot="comments-panel"
      aria-label="Comments"
      style={{ width: COMMENTS_PANEL_WIDTH }}
      className="absolute top-3.5 right-3.5 bottom-3.5 z-[9] flex flex-col overflow-hidden rounded-lg border border-line bg-surface shadow-md"
    >
      <div className="flex flex-none items-center gap-2 border-b border-line py-2 pr-2 pl-3">
        {board && (
          <Button
            variant="ghost"
            size="icon-sm"
            className="size-6 min-w-0 text-fg-3"
            aria-label="Back to comments"
            onClick={() => {
              setBoard(false);
            }}
          >
            <Icon icon={ChevronLeft} size={14} />
          </Button>
        )}
        <span className="flex-1 text-[13px] font-semibold text-fg">
          {board ? 'Board' : 'Comments'}
        </span>
        <Button
          variant="ghost"
          size="icon-sm"
          className="size-6 min-w-0 text-fg-3"
          aria-label="Close comments"
          onClick={closeComments}
        >
          <Icon icon={X} size={14} />
        </Button>
      </div>
      {board ? (
        <div className="min-h-0 flex-1 overflow-y-auto px-3 pb-3">
          <Suspense
            fallback={
              <p role="status" className="py-4 text-sm text-fg-2">
                Loading comments…
              </p>
            }
          >
            <ActivityStream subject={boardKey} anchor={null} />
          </Suspense>
        </div>
      ) : (
        <>
          <div className="flex-none px-3 py-2">
            <div
              role="group"
              aria-label="Show comments"
              className="inline-flex rounded-[7px] border border-line bg-sunken p-0.5"
            >
              {TABS.map((tab) => (
                <button
                  key={tab.id}
                  type="button"
                  aria-pressed={filter === tab.id}
                  className="rounded-[5px] px-2.5 py-[3px] text-xs font-medium text-fg-2 aria-pressed:bg-surface aria-pressed:text-fg aria-pressed:shadow-sm"
                  onClick={() => {
                    commentsFilter.set(tab.id);
                  }}
                >
                  {tab.label}
                </button>
              ))}
            </div>
          </div>
          <div className="min-h-0 flex-1 overflow-y-auto px-1.5 pb-1.5">
            <button
              type="button"
              className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] text-fg hover:bg-hover"
              onClick={() => {
                setBoard(true);
              }}
            >
              <span className="flex-1 font-medium">Board</span>
              <span className="text-xs text-fg-3">Comments on the whole board</span>
            </button>
            <Suspense
              fallback={
                <p role="status" className="px-2 py-4 text-sm text-fg-2">
                  Loading comments…
                </p>
              }
            >
              <ThreadRows ui={ui} boardKey={boardKey} filter={filter} />
            </Suspense>
          </div>
        </>
      )}
    </aside>
  );
}

function ThreadRows({
  ui,
  boardKey,
  filter,
}: {
  ui: BoardUi;
  boardKey: string;
  filter: CommentsFilter;
}) {
  const { threads, loading, error } = useCommentThreads(boardKey);
  if (error) {
    return (
      <p role="alert" className="px-2 py-4 text-sm text-fg-2">
        Could not load comments
      </p>
    );
  }
  if (loading) {
    return (
      <p role="status" className="px-2 py-4 text-sm text-fg-2">
        Loading comments…
      </p>
    );
  }
  const pins = filterPins(buildPins(threads), filter);
  if (pins.length === 0) {
    return <p className="px-2 py-5 text-[13px] text-fg-2">No {filter} comments.</p>;
  }
  const jump = (pin: Pin): void => {
    jumpToPin(ui, pin);
    openThread(pin.anchor, pin.id);
  };
  return (
    <ul aria-label={`${filter === 'open' ? 'Open' : 'Resolved'} comments`}>
      {pins.map((pin) => (
        <li key={pin.id}>
          <button
            type="button"
            className="flex w-full items-start gap-2 rounded-md px-2 py-2 text-left text-[13px] text-fg hover:bg-hover"
            onClick={() => {
              jump(pin);
            }}
          >
            <PersonAvatar userId={pin.authorId} className="size-[22px] flex-none" />
            <span className="min-w-0 flex-1">
              <span className="flex items-center gap-1.5">
                <span className="font-medium">
                  <PersonName userId={pin.authorId} />
                </span>
                <span
                  className="text-fg-3"
                  aria-label={pin.count === 1 ? '1 comment' : `${String(pin.count)} comments`}
                >
                  {pin.count}
                </span>
              </span>
              <span className="block truncate text-fg-2">{pin.excerpt}</span>
            </span>
          </button>
        </li>
      ))}
    </ul>
  );
}
