import { formatTagParam, parseTagParam } from '@wrapt/board-engine';
import { useRouter, useRouterState } from '@tanstack/react-router';
import { useCallback, useEffect, useRef } from 'react';
import type { BoardUi } from '../board-ui';
import { useTagFilter } from '../ui-hooks';

/**
 * Keeps the tag filter and a `?tag=` value in step, in both directions: a value that arrives (the
 * page opens with it, or the person goes back) becomes the filter, and a filter the person
 * changes is written back through `write` (undefined: the param is dropped). Each side only acts
 * when the other differs, so the two never chase each other.
 */
export function useTagFilterParam(
  ui: BoardUi,
  param: string | undefined,
  write: (next: string | undefined) => void,
): void {
  const tags = useTagFilter(ui);
  const formatted = formatTagParam(tags);
  // The filter value this hook last saw, so the first render (an empty filter next to a URL that
  // has tags) is not taken for the person clearing it.
  const seen = useRef(formatted);
  // The URL changed (a link, back or forward): it is the filter now.
  useEffect(() => {
    ui.setTagFilter(parseTagParam(param));
  }, [ui, param]);
  // The filter changed (a chip, Clear, closing the find bar): the URL follows.
  useEffect(() => {
    if (formatted === seen.current) return;
    seen.current = formatted;
    if (formatted !== formatTagParam(parseTagParam(param))) write(formatted);
    // `param` and `write` are read only to compare and send: a change of the URL is the effect above.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [formatted]);
}

/** `useTagFilterParam` wired to the router: the board page's `?tag=`, replaced in place. */
export function useTagFilterUrl(ui: BoardUi): void {
  const router = useRouter();
  const param = useRouterState({
    select: (state) => (state.location.search as { tag?: string }).tag,
  });
  const write = useCallback(
    (next: string | undefined) => {
      void router.navigate({
        to: '.',
        params: true,
        search: (previous: Record<string, unknown>) => ({ ...previous, tag: next }),
        hash: true,
        replace: true,
        resetScroll: false,
      } as never);
    },
    [router],
  );
  useTagFilterParam(ui, param, write);
}
