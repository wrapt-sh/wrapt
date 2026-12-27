import { useEffect } from 'react';
import { useQueries, useQueryClient } from '@tanstack/react-query';
import { useOptionalRealtimeClient } from '@wrapt/api-client/realtime/react';
// Router context, not `@/shell/services`: that module imports the registry, which imports the SDK
// that lazily loads this file (a dependency cycle).
import { useRouter } from '@tanstack/react-router';
import {
  commentPageAfters,
  commentScheduler,
  commentsPageKey,
  commentsPageQuery,
  invalidateComments,
  type CommentDto,
  type Page_CommentDto,
} from './api';

export function compareComments(a: CommentDto, b: CommentDto): number {
  return Date.parse(a.created_at) - Date.parse(b.created_at) || a.id.localeCompare(b.id);
}

/** All pages remain observed. The scheduler bounds every trigger, including bridge refetches. */
export function useCommentPages(subject: string) {
  const { api } = useRouter().options.context.shell,
    client = useQueryClient(),
    realtime = useOptionalRealtimeClient();
  const afters = commentPageAfters(client, subject);
  const pages = useQueries({
    queries: afters.map((after) => commentsPageQuery(api, subject, after)),
  });
  // A promoted page keeps its priority until its data has been updated after the promotion.
  useEffect(() => {
    const scheduler = commentScheduler(client);
    pages.forEach((page, index) => {
      const after = afters[index];
      if (after !== undefined && page.dataUpdatedAt > 0) {
        scheduler.settled(subject, after, page.dataUpdatedAt);
      }
    });
  }, [client, subject, pages, afters]);
  useEffect(
    () =>
      realtime?.onFrame('notify', (frame, topics) => {
        if (!topics.includes(`activity:${subject}`) || !frame.kind.startsWith('comments.comment.'))
          return;
        const afters = commentPageAfters(client, subject);
        let after = afters.at(-1) ?? null;
        if (
          frame.kind === 'comments.comment.edited' ||
          frame.kind === 'comments.comment.deleted' ||
          frame.kind === 'comments.comment.closed' ||
          frame.kind === 'comments.comment.reopened'
        ) {
          for (const candidate of afters) {
            const page = client.getQueryData<Page_CommentDto>(commentsPageKey(subject, candidate));
            if (page?.items.some((comment) => comment.id === frame.id)) {
              after = candidate;
              break;
            }
          }
        }
        commentScheduler(client).promote(subject, after);
      }),
    [client, realtime, subject],
  );

  const byId = new Map<string, CommentDto>();
  for (const page of pages)
    for (const row of page.data?.items ?? []) {
      const previous = byId.get(row.id);
      if (!previous || previous.version <= row.version) byId.set(row.id, row);
    }
  const error = pages.find((page) => page.isError)?.error ?? null;
  return {
    rows: error ? [] : [...byId.values()].sort(compareComments),
    error,
    loading: pages[0]?.isPending ?? true,
    loadingMore: pages.slice(1).some((page) => page.isPending),
    retry: () => invalidateComments(subject),
  };
}
