import { useNavigate, useRouterState } from '@tanstack/react-router';
import { useEffect } from 'react';
import { firstLoopKey } from '../list-model';
import { useLoopList } from '../hooks/useLoopList';
import { loopSearchSchema, type LoopSearch } from '../search-params';
import { LoopsEmpty } from './LoopsEmpty';

/**
 * The body of `/loops`: once the list has loaded it replaces the URL with the first loop of the
 * first group; with no loops it shows the empty state (D3). While the loop dialog is open
 * (`?new=1`, as the palette's *New loop* opens it) it stays put: `/loops` and `/loops/$key` are
 * different routes, so handing over would remount the frame and drop what was typed. Closing the
 * dialog removes `new` and the hand-over follows.
 *
 * The hand-over follows the router's location, not this render's `search`. A navigation moves the
 * location at once but renders in a transition, so a list that arrived in between found the
 * landing still without `new`, and the hand-over replaced a *New loop* click (or a visit to another
 * page) already under way, so the dialog never opened (browser journey, slow CI runners, 2026-10-29).
 */
export function LoopsHome({ search }: { search: LoopSearch }) {
  const list = useLoopList();
  const navigate = useNavigate();
  const landing = useRouterState({ select: (state) => isBareLanding(state.location) });
  const first = list.status === 'success' ? firstLoopKey(list.groups) : undefined;
  const empty = list.status === 'success' && first === undefined;
  const dialogOpen = search.new === 1;
  useEffect(() => {
    if (first === undefined || dialogOpen || !landing) return;
    void navigate({ to: '/loops/$key', params: { key: first }, search, replace: true });
  }, [first, dialogOpen, landing, navigate, search]);
  if (empty) return <LoopsEmpty />;
  // Behind the open dialog the pane waits, blank, for the person to finish or cancel.
  if (dialogOpen && list.status === 'success') return null;
  return (
    <div
      role="status"
      aria-label="Loading loops"
      className="m-6 h-40 animate-pulse rounded-md bg-sunken motion-reduce:animate-none"
    />
  );
}

/** Whether the router is headed for `/loops` itself: not for a loop, another page or the dialog. */
function isBareLanding(location: { pathname: string; search: unknown }): boolean {
  return (
    /^\/loops\/?$/.test(location.pathname) && loopSearchSchema.parse(location.search).new !== 1
  );
}
