import { Button, cn, useVirtualRows } from '@wrapt/ui';
import { useEffect, useEffectEvent, useState, type ReactNode } from 'react';
import { EditorWarmup } from '../editor/EditorWarmup';
import { useEditorServices } from '../editor/services';
import { CommentBox } from './CommentBox';
import { CommentItem } from './CommentItem';
import { useCommentPages } from './pages';
import { buildThreads, rowsForAnchor, rowsForRoot } from './threads';
import type { CommentAnchor, CommentDto } from './api';
import { useCommentScroll } from './page-scroll';

export interface ActivityStreamProps {
  subject: string;
  /**
   * `panel` (default): the "Comments" section with its heading and an always-present composer.
   * `page`: no heading and no chrome of its own, for a host that places comments under a title
   * (Notes); it renders only when there are comments or the composer is open.
   * `thread`: one anchored thread without a heading (a pin's popover); the composer is always
   * present, and replies to the thread when it exists.
   */
  variant?: 'panel' | 'page' | 'thread';
  /**
   * Restricts the stream to the threads anchored here (an item `{ item }` or a point `{x, y}`); `null`
   * restricts it to threads with no anchor. Left out, every thread shows (the default). A new
   * thread is created with the anchor, and a reply joins the existing thread.
   */
  anchor?: CommentAnchor | null;
  /**
   * `thread` only, with `anchor`: which thread of that anchor. A root comment id shows that one
   * thread (several can share an anchor) and the composer replies to it; `null` shows none and
   * the composer starts a new thread at the anchor. Left out, the anchor's first thread.
   */
  rootId?: string | null;
  /** `thread` with `rootId` null only: the new thread's root comment was created. */
  onThreadCreated?: (rootId: string) => void;
  /** `page` only: show the composer (focused). */
  composerOpen?: boolean;
  /** `page` only: text for the empty composer, such as a quoted selection. */
  initialDraft?: string;
  /** `page` only: the composer was cancelled or its comment was delivered. */
  onComposerClose?: () => void;
  /**
   * `panel` only: the compact look, for a host that places Activity under a task. The heading
   * reads "Activity" and the composer is a "Leave a comment…" card with icon buttons.
   */
  compact?: boolean;
  /** `panel` only: right-aligned in the heading row (a Subscribe button, for example). */
  headerActions?: ReactNode;
  /** `panel` with `compact` only: shows an attach button on the composer and gets the files. */
  onAttach?: (files: File[]) => void;
}

export function ActivityStream({ subject, ...rest }: ActivityStreamProps) {
  // Remount the local composers when a host changes its subject without remounting the stream.
  return <Stream key={subject} subject={subject} {...rest} />;
}
function Stream({
  subject,
  variant = 'panel',
  composerOpen = false,
  initialDraft,
  onComposerClose,
  anchor,
  rootId,
  onThreadCreated,
  compact = false,
  headerActions,
  onAttach,
}: ActivityStreamProps) {
  const all = useCommentPages(subject);
  const rows =
    typeof rootId === 'string'
      ? rowsForRoot(all.rows, rootId)
      : rootId === null
        ? []
        : anchor === undefined
          ? all.rows
          : rowsForAnchor(all.rows, anchor);
  const pages = { ...all, rows };
  const threadRoot =
    typeof rootId === 'string' || (rootId === undefined && anchor)
      ? buildThreads(pages.rows)[0]?.root
      : undefined;
  const services = useEditorServices();
  const [createdId, setCreatedId] = useState<string | null>(null);
  if (variant === 'page') {
    if (!pages.error && !pages.loading && pages.rows.length === 0 && !composerOpen) return null;
    return (
      <section
        aria-label="Page comments"
        className="mt-3.5 mb-1 flex flex-col gap-3 border-y border-line py-3 text-[14px] text-fg"
      >
        <EditorWarmup preset="comment" services={services} />
        {pages.error ? (
          <div role="alert" className="flex items-center gap-2 text-fg-2">
            <span>Could not load comments</span>
            <Button
              size="sm"
              onClick={() => {
                void pages.retry();
              }}
            >
              Retry
            </Button>
          </div>
        ) : pages.loading ? (
          <p role="status" className="text-sm text-fg-2">
            Loading comments…
          </p>
        ) : (
          <>
            {pages.rows.length > 0 && (
              <CommentRows
                rows={pages.rows}
                activeId={createdId}
                onCreated={setCreatedId}
                layout="page"
              />
            )}
            {composerOpen && (
              <CommentBox
                key={initialDraft ?? ''}
                subject={subject}
                rows={pages.rows}
                onCreated={setCreatedId}
                // eslint-disable-next-line jsx-a11y/no-autofocus -- The composer opens on a click.
                autoFocus
                inline
                {...(initialDraft !== undefined ? { initialDraft } : {})}
                {...(onComposerClose ? { onCancel: onComposerClose, onDone: onComposerClose } : {})}
              />
            )}
          </>
        )}
      </section>
    );
  }
  if (variant === 'thread') {
    return (
      <section aria-label="Comment thread" className="text-fg">
        <EditorWarmup preset="comment" services={services} />
        {pages.error ? (
          <div role="alert" className="space-y-2 py-2">
            <p className="text-md text-fg-2">Could not load comments</p>
            <Button
              size="sm"
              onClick={() => {
                void pages.retry();
              }}
            >
              Retry
            </Button>
          </div>
        ) : pages.loading ? (
          <p role="status" className="py-2 text-sm text-fg-2">
            Loading comments…
          </p>
        ) : (
          <>
            {pages.rows.length > 0 && (
              <CommentRows rows={pages.rows} activeId={createdId} onCreated={setCreatedId} />
            )}
            <div className={pages.rows.length > 0 ? 'mt-3 border-t border-line pt-3' : ''}>
              <CommentBox
                subject={subject}
                rows={pages.rows}
                onCreated={(id) => {
                  setCreatedId(id);
                  if (rootId === null) onThreadCreated?.(id);
                }}
                {...(threadRoot ? { parentId: threadRoot.id } : {})}
                {...(anchor != null && typeof rootId !== 'string' && !threadRoot ? { anchor } : {})}
              />
            </div>
          </>
        )}
      </section>
    );
  }
  return (
    <section aria-labelledby="comments" className="mt-4 border-t border-line pt-5 text-fg">
      <EditorWarmup preset="comment" services={services} />
      {headerActions === undefined ? (
        <h2
          id="comments"
          className={cn('mb-3 scroll-mt-4 font-semibold', compact ? 'text-md' : 'text-lg')}
        >
          {compact ? 'Activity' : 'Comments'}
        </h2>
      ) : (
        <div className="mb-3 flex items-center justify-between gap-3">
          <h2
            id="comments"
            className={cn('scroll-mt-4 font-semibold', compact ? 'text-md' : 'text-lg')}
          >
            {compact ? 'Activity' : 'Comments'}
          </h2>
          <div className="flex items-center gap-2">{headerActions}</div>
        </div>
      )}
      {pages.error ? (
        <div role="alert" className="space-y-2 py-4">
          <p className="text-md text-fg-2">Could not load comments</p>
          <Button
            size="sm"
            onClick={() => {
              void pages.retry();
            }}
          >
            Retry
          </Button>
        </div>
      ) : pages.loading ? (
        <div role="status" className="space-y-3 py-4">
          <p className="text-sm text-fg-2">Loading comments…</p>
          <div
            aria-hidden="true"
            className="h-12 animate-pulse rounded-md bg-hover motion-reduce:animate-none"
          />
        </div>
      ) : (
        <>
          {pages.rows.length ? (
            <CommentRows rows={pages.rows} activeId={createdId} onCreated={setCreatedId} />
          ) : (
            <p className={cn('text-md', compact ? 'text-fg-3' : 'py-4 text-fg-2')}>
              No comments yet.
            </p>
          )}
          {pages.loadingMore && (
            <p role="status" className="py-3 text-sm text-fg-2">
              Loading more comments…
            </p>
          )}
          <div className={compact ? 'mt-3' : 'mt-4 border-t border-line pt-4'}>
            <CommentBox
              subject={subject}
              rows={pages.rows}
              onCreated={setCreatedId}
              {...(compact ? { compact: true } : {})}
              {...(compact && onAttach !== undefined ? { onAttach } : {})}
            />
          </div>
        </>
      )}
    </section>
  );
}
function CommentRows({
  rows,
  activeId,
  onCreated,
  layout = 'panel',
}: {
  rows: readonly CommentDto[];
  activeId: string | null;
  onCreated: (id: string) => void;
  layout?: 'panel' | 'page';
}) {
  const { listRef, scrollElement, offset, hasPageScroll } = useCommentScroll();
  const rendered = buildThreads(rows).flatMap((thread) => [
    { comment: thread.root, rootId: thread.root.id, orphan: thread.orphan },
    ...thread.replies.map((comment) => ({ comment, rootId: thread.root.id, orphan: false })),
  ]);
  const activeIndex = rendered.findIndex((entry) => entry.comment.id === activeId);
  const {
    virtual: isVirtual,
    items,
    totalSize,
    measureElement,
    scrollToIndex,
  } = useVirtualRows({
    // The first virtual item represents the content above the list in the page's scroller.
    count: rendered.length + 1,
    threshold: 201,
    getScrollElement: () => scrollElement,
    estimateSize: (index) => (index === 0 ? offset : 140),
    ...(activeIndex >= 0 ? { activeIndex: activeIndex + 1 } : {}),
    measure: true,
  });
  const reveal = useEffectEvent((index: number) => {
    scrollToIndex(index + 1);
  });
  useEffect(() => {
    if (activeId && activeIndex >= 0) reveal(activeIndex);
  }, [activeId, activeIndex]);
  return (
    <div className={isVirtual && !hasPageScroll ? 'max-h-[70vh] overflow-y-auto' : ''}>
      <p className="sr-only">
        {rows.length === 1 ? '1 comment' : `${String(rows.length)} comments`}
      </p>
      <ol
        ref={listRef}
        aria-label="Comment threads"
        data-comment-count={rows.length}
        className="relative"
        style={isVirtual ? { height: Math.max(0, totalSize - offset) } : undefined}
      >
        {isVirtual && (
          <li
            aria-hidden="true"
            ref={measureElement}
            data-index={0}
            className="invisible pointer-events-none absolute"
            style={{ height: offset, top: -offset, width: 1 }}
          />
        )}
        {items.map((row) => {
          const entry = rendered[row.index - 1];
          if (!entry) return null;
          return (
            <li
              key={entry.comment.id}
              ref={measureElement}
              data-index={row.index}
              aria-posinset={row.index}
              aria-setsize={rendered.length}
              className={layout === 'page' ? '' : 'border-b border-line last:border-0'}
              style={
                isVirtual
                  ? {
                      position: 'absolute',
                      top: 0,
                      left: 0,
                      width: '100%',
                      transform: `translateY(${String(row.start - offset)}px)`,
                    }
                  : undefined
              }
            >
              <CommentItem {...entry} rows={rows} onCreated={onCreated} layout={layout} />
            </li>
          );
        })}
      </ol>
    </div>
  );
}
