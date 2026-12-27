import { newIdempotencyKey } from '@wrapt/api-client/query';
import { useMutation } from '@tanstack/react-query';
// Router context, not `@/shell/services` (see pages.ts).
import { useRouter } from '@tanstack/react-router';
import { guardedMutationFn } from '@/data/write-guard';
import { closeComment, invalidateComments, reopenComment } from './api';
import { useCommentPages } from './pages';
import { buildThreads, type CommentThread } from './threads';

/**
 * The subject's comment threads (root and replies), live: the same pages and refetch rules as
 * `ActivityStream`, for hosts that draw their own markers (Boards' pins).
 */
export function useCommentThreads(subject: string): {
  threads: CommentThread[];
  loading: boolean;
  error: Error | null;
} {
  const pages = useCommentPages(subject);
  return {
    threads: pages.error ? [] : buildThreads(pages.rows),
    loading: pages.loading,
    error: pages.error,
  };
}

/** Closes or reopens a thread (`POST /comments/{id}:close` or `:reopen`) and refreshes the subject. */
export function useResolveThread(subject: string) {
  const { api } = useRouter().options.context.shell;
  return useMutation<unknown, Error, { id: string; resolved: boolean }>({
    mutationFn: guardedMutationFn(({ id, resolved }: { id: string; resolved: boolean }) =>
      resolved
        ? closeComment(api, id, newIdempotencyKey())
        : reopenComment(api, id, newIdempotencyKey()),
    ),
    onSuccess: () => invalidateComments(subject),
  });
}

export type { CommentThread } from './threads';
export type { CommentAnchor, CommentDto } from './api';
