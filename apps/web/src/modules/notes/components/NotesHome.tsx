import { Button } from '@wrapt/ui';
import type { UseQueryResult } from '@tanstack/react-query';
import { Navigate, useRouterState } from '@tanstack/react-router';
import type { NoteList } from '../types';

/**
 * `/notes`: the mockup always shows a page, so the landing hands over to the most recently updated
 * page the caller can read (a replace, so Back leaves Notes), carrying the dialog search params
 * (`new`, `attach`...) so the dialogs open over that page. With no page it says so.
 *
 * The handover happens only while the router is still headed for `/notes`. Its location moves as
 * soon as a navigation starts, and the landing stays on screen until the next page has loaded.
 * `<Navigate>` navigates again on every render, so a recent list that arrived (or was refetched)
 * in that time took the user from a page they had just opened or created back to the most recent
 * one (e2e notes.spec.ts).
 *
 * The handover carries the search of the router's current location, not this render's: a visit
 * that arrives while the landing is still mounted (the palette's "New page", `/notes?new=1`, while
 * the page loads) renders before the landing's own search has caught up, which dropped `new`.
 */
export function NotesHome({ recent }: { recent: UseQueryResult<NoteList> }) {
  const landing = useRouterState({
    select: (state) => /^\/notes\/?$/.test(state.location.pathname),
  });
  if (!landing) return null;
  if (recent.isPending) return <p className="p-8 text-md text-fg-3">Loading pages…</p>;
  if (recent.isError) {
    return (
      <p role="alert" className="p-8 text-md text-bad-ink">
        Could not load the pages.{' '}
        <Button
          size="sm"
          onClick={() => {
            void recent.refetch();
          }}
        >
          Retry
        </Button>
      </p>
    );
  }
  const first = recent.data.items[0];
  if (!first) {
    return (
      <div className="mx-auto max-w-[760px] px-8 pt-[34px]">
        <p className="text-md text-fg-3">No pages yet — create one or import</p>
      </div>
    );
  }
  return (
    <Navigate
      to="/notes/$key"
      params={{ key: first.key }}
      search={(previous) => previous}
      replace
    />
  );
}
