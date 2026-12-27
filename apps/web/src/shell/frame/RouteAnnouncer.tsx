import { useRouterState } from '@tanstack/react-router';
import { useEffect, useRef } from 'react';
import { announce, useAnnouncerStore } from './announcer';
import { useViewInfo } from './view-info';
import { useInboxCounts } from './use-inbox-counts';

/**
 * Document title, route-change focus and the polite announcement (ADR-0026 "Focus management").
 *
 * - The title is `<view title> · Wrapt`.
 * - Other shell code can announce through `announce()` ("Link copied"); it shares this region.
 * - When the pathname changes (not a search-only change), focus moves to the view's `h1` and the
 *   live region says the title and the active tab ("Threads, Loops"). Focus inside an open
 *   dialog stays there.
 * - The first load never moves focus, a deep link to `/r/<ref>` that redirects included: the
 *   change is measured on `resolvedLocation`, which is empty until the router has settled its
 *   first location (after any redirect). The first settled pathname is recorded, not acted on.
 *   An in-app navigation to `/r/<ref>` settles on a new pathname and does move focus.
 */
export function RouteAnnouncer() {
  const resolvedPath = useRouterState({ select: (s) => s.resolvedLocation?.pathname });
  const { title, activeTab } = useViewInfo();
  const unread = useInboxCounts()?.unread ?? 0;
  const announcement = activeTab ? `${title}, ${activeTab.label}` : title;
  const settledPath = useRef<string | undefined>(undefined);
  const message = useAnnouncerStore((state) => state.message);
  const seq = useAnnouncerStore((state) => state.seq);

  useEffect(
    () => () => {
      useAnnouncerStore.getState().clear();
    },
    [],
  );

  useEffect(() => {
    document.title = `${unread > 0 ? `(${String(unread)}) ` : ''}${title} · Wrapt`;
  }, [title, unread]);

  useEffect(() => {
    if (resolvedPath === undefined) return;
    const previous = settledPath.current;
    settledPath.current = resolvedPath;
    if (previous === undefined || previous === resolvedPath) return;
    announce(announcement);
    // An open overlay traps focus (ADR-0026 "Overlays"): a dialog that opened with the navigation,
    // such as `/threads?new=1` handing over to the latest thread, keeps its first field.
    if (document.activeElement?.closest('[role="dialog"], [role="alertdialog"]')) return;
    document.querySelector<HTMLElement>('[data-view-heading]')?.focus();
  }, [resolvedPath, announcement]);

  return (
    <div role="status" aria-live="polite" aria-atomic="true" className="sr-only">
      {message && <span key={seq}>{message}</span>}
    </div>
  );
}
