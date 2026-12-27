import { ApiError, newIdempotencyKey } from '@wrapt/api-client/query';
import {
  AgentMark,
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useState } from 'react';
import { getDataLayer } from '@/data/current';
import { notify } from '@/data/notify';
import { guardedMutationFn, useWriteState } from '@/data/write-guard';
import { PersonAvatar } from '@/shell/people/PersonAvatar';
import { PersonName } from '@/shell/people/PersonName';
// Router context, not `@/shell/services`: that module imports the registry, which imports the SDK
// that lazily loads this file (a dependency cycle).
import { useRouter } from '@tanstack/react-router';
import { fullTime, relativeTime } from '@/shell/inbox/time';
import { deleteComment, invalidateComments, type CommentDto } from './api';
import { CommentBox } from './CommentBox';
import { MarkdownText } from './MarkdownText';

export function CommentItem({
  comment,
  rootId,
  orphan = false,
  rows,
  onCreated,
  layout = 'panel',
}: {
  comment: CommentDto;
  rootId: string;
  orphan?: boolean;
  rows: readonly CommentDto[];
  onCreated: (id: string) => void;
  /** `page`: the mockup's `.page-comments .pc` row (avatar, name and time, text); actions on hover. */
  layout?: 'panel' | 'page';
}) {
  const page = layout === 'page';
  const { user, api } = useRouter().options.context.shell,
    writeState = useWriteState(),
    layer = getDataLayer();
  const [editing, setEditing] = useState(false),
    [replying, setReplying] = useState(false),
    [confirming, setConfirming] = useState(false);
  const own = user.id === comment.author_user_id,
    root = rootId === comment.id;
  const remove = useMutation<unknown, Error, { key: string; generation: number }>({
    mutationFn: guardedMutationFn((vars: { key: string; generation: number }) =>
      deleteComment(api, comment, vars.key),
    ),
    onSuccess: (_data, vars) => {
      if (vars.generation !== layer.generation.current()) return;
      setConfirming(false);
      void invalidateComments(comment.subject_ref);
    },
    onError: (error, vars) => {
      if (vars.generation !== layer.generation.current()) return;
      const message =
        error instanceof ApiError && error.status === 412
          ? 'This comment changed. Reload it.'
          : 'Could not delete comment';
      notify({ title: message });
      if (error instanceof ApiError && error.status === 412)
        void invalidateComments(comment.subject_ref);
    },
  });
  return (
    <article
      data-comment-id={comment.id}
      data-root-id={rootId}
      className={
        page
          ? `group/pc relative flex items-start gap-2.5 text-[14px] ${root ? '' : 'ml-8'}`
          : root
            ? 'py-4'
            : 'ml-5 border-l border-line py-3 pl-4'
      }
    >
      {page && (
        <PersonAvatar userId={comment.author_user_id} className="mt-px size-[22px] flex-none" />
      )}
      <div className={page ? 'min-w-0 flex-1' : 'contents'}>
        <header
          className={`flex flex-wrap items-center gap-x-2 gap-y-1 ${
            page ? 'mb-0 items-baseline text-[13px]' : 'mb-2 text-sm'
          }`}
        >
          {comment.author_via ? (
            <>
              <AgentMark agent="agent" label="Agent" size="sm" />
              <PersonName
                className="font-medium"
                userId={comment.author_user_id}
                actorKind="agent"
              />
            </>
          ) : (
            <PersonName
              className={page ? 'font-semibold' : 'font-medium'}
              userId={comment.author_user_id}
            />
          )}
          <time
            dateTime={comment.created_at}
            title={fullTime(comment.created_at)}
            className="text-fg-3"
          >
            {relativeTime(comment.created_at)}
          </time>
          {comment.edited_at && <span className="text-fg-3">edited</span>}
        </header>
        {orphan && <p className="mb-2 text-sm text-fg-2">The parent comment is not loaded.</p>}
        {comment.deleted_at ? (
          <p className="text-md italic text-fg-3">Comment deleted</p>
        ) : editing ? (
          <CommentBox
            subject={comment.subject_ref}
            comment={comment}
            rows={rows}
            onCancel={() => {
              setEditing(false);
            }}
            onDone={() => {
              setEditing(false);
            }}
          />
        ) : (
          <div className={page ? '[&>div]:text-[14px]' : undefined}>
            <MarkdownText markdown={comment.body_md} />
          </div>
        )}
        {!editing && (
          <div
            className={
              page
                ? 'absolute top-0 right-0 flex gap-1 rounded-md bg-bg opacity-0 transition-opacity duration-150 focus-within:opacity-100 group-hover/pc:opacity-100'
                : 'mt-2 flex gap-1'
            }
          >
            {root && (
              <Button
                variant="ghost"
                size="sm"
                disabled={writeState.disabled}
                title={writeState.label ?? undefined}
                onClick={() => {
                  setReplying(true);
                }}
              >
                Reply
              </Button>
            )}
            {!comment.deleted_at && own && (
              <Button
                variant="ghost"
                size="sm"
                disabled={writeState.disabled}
                title={writeState.label ?? undefined}
                onClick={() => {
                  setEditing(true);
                }}
              >
                Edit
              </Button>
            )}
            {!comment.deleted_at && (own || user.role === 'admin') && (
              <Button
                variant="ghost"
                size="sm"
                disabled={writeState.disabled}
                title={writeState.label ?? undefined}
                onClick={() => {
                  setConfirming(true);
                }}
              >
                Delete
              </Button>
            )}
          </div>
        )}
        {replying && (
          <div className="mt-3 border-l border-line pl-4">
            <CommentBox
              subject={comment.subject_ref}
              parentId={rootId}
              rows={rows}
              onCreated={onCreated}
              onCancel={() => {
                setReplying(false);
              }}
              onDone={() => {
                setReplying(false);
              }}
            />
          </div>
        )}
        <Dialog open={confirming} onOpenChange={setConfirming}>
          <DialogContent>
            <DialogHeader>
              <DialogTitle>Delete comment?</DialogTitle>
              <DialogDescription>
                The comment will be replaced with “Comment deleted”. Its replies will stay.
              </DialogDescription>
            </DialogHeader>
            {writeState.label && <p className="px-5 text-sm text-fg-2">{writeState.label}</p>}
            {remove.isError && (
              <p role="alert" className="px-5 text-sm text-bad-ink">
                {remove.error instanceof ApiError && remove.error.status === 412
                  ? 'This comment changed. Reload it.'
                  : 'Could not delete comment'}
              </p>
            )}
            <DialogFooter>
              <Button
                onClick={() => {
                  setConfirming(false);
                }}
              >
                Cancel
              </Button>
              <Button
                variant="primary"
                disabled={remove.isPending || writeState.disabled}
                onClick={() => {
                  remove.mutate({
                    key: newIdempotencyKey(),
                    generation: layer.generation.current(),
                  });
                }}
              >
                Delete comment
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      </div>
    </article>
  );
}
