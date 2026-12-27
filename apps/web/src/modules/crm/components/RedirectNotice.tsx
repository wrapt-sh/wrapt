import { useRouterState } from '@tanstack/react-router';

/**
 * The one-line notice under the title of a page that was opened by a merged key (CC6 D23): "C-12
 * was merged into this company". The page replaces the route with the survivor's key and carries
 * the old key in the history state, so the notice survives the replace.
 */
export function useMergedFrom(redirectedFrom: string | null | undefined): string | undefined {
  const state = useRouterState({
    select: (s) => (s.location.state as { mergedFrom?: string } | undefined)?.mergedFrom,
  });
  return redirectedFrom ?? state;
}

export function RedirectNotice({ from, what }: { from: string | undefined; what: string }) {
  if (!from) return null;
  return (
    <p role="status" className="text-sm text-fg-3">{`${from} was merged into this ${what}`}</p>
  );
}
