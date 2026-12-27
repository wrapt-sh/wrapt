import { useNavigate, useRouterState } from '@tanstack/react-router';
import { useEffect } from 'react';
import { useExperimentList } from '../hooks/useExperimentList';
import { effectiveTab } from '../list-model';
import { abSearchSchema, type AbSearch } from '../search-params';

/**
 * The body of `/ab`: once the list has loaded it replaces the URL with the first test of the tab
 * (the mockup selects the first row); with none it shows an empty pane. While the New test modal
 * is open (`?new=1`) it stays put: `/ab` and `/ab/$ref` are different routes, so handing over
 * would remount the frame and drop what was typed.
 */
export function AbHome({ search }: { search: AbSearch }) {
  const navigate = useNavigate();
  const landing = useRouterState({
    select: (s) =>
      /^\/ab\/?$/.test(s.location.pathname) && abSearchSchema.parse(s.location.search).new !== 1,
  });
  const list = useExperimentList(effectiveTab(search.tab, undefined));
  const first = list.status === 'success' ? list.rows[0]?.key : undefined;
  const dialogOpen = search.new === 1;
  useEffect(() => {
    if (first === undefined || dialogOpen || !landing) return;
    void navigate({
      to: '/ab/$ref',
      params: { ref: first },
      search: search.tab ? { tab: search.tab } : {},
      replace: true,
    });
  }, [first, dialogOpen, landing, navigate, search.tab]);
  if (list.status === 'success' && first === undefined) {
    return (
      <p className="px-7 pt-6 text-fg-3">Pick a test from the list, or start one from a task.</p>
    );
  }
  return null;
}
