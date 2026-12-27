import { Icon } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { FileText } from 'lucide-react';
import { useMemo, type ReactNode } from 'react';
import { EntityLink } from '@/shell/entity/EntityLink';
import { iconFor } from '@/shell/frame/icons';
import { useProjectModules } from '@/shell/projects/current';
import type { LiveRow } from '@/shell/sdk/manifest';
import { useShellServices } from '@/shell/services';
import { ErrorState } from '@/shell/states/States';
import { useHomeClock } from './clock';
import { ListLoading } from './HomeSection';
import { byRank, runningOf, useHomeSources, type HomeSource } from './sources';

/** At most this many rows (plan E10). */
export const MAX_LIVE_ROWS = 5;

/**
 * What the Live now word needs (Home Focus plan D3, D7): the modules' `homeLive` sources, mounted
 * with Home so the word has its count before its list is opened. `running` adds up what each source
 * says it has running, not its rows (SHL-FR-146). `hosts` must be rendered for the sources to run.
 */
export function useLiveNow() {
  const modules = useProjectModules();
  const clock = useHomeClock();
  const sources = useMemo(
    () =>
      modules.flatMap((m): HomeSource<LiveRow>[] =>
        m.homeLive ? [{ module: m.id, Source: m.homeLive }] : [],
      ),
    [modules],
  );
  const { hosts, states } = useHomeSources(sources, clock);
  const failed = states.flatMap(({ state }) => (state.status === 'failed' ? [state.retry] : []));
  const rows = byRank(states).slice(0, MAX_LIVE_ROWS);
  return {
    hosts,
    loading: states.some(({ state }) => state.status === 'pending'),
    failed,
    /** Nothing could be read: the list says so with Retry, and the word has no count (plan D3). */
    unread: rows.length === 0 && failed.length > 0,
    rows,
    running: runningOf(states),
  };
}
export type LiveNowData = ReturnType<typeof useLiveNow>;

/** The quiet part of a row with its dot (mockup `lpLiveRow`): "AB-14 · 67% of sample". */
function Quiet({ row }: { row: LiveRow }) {
  const quiet = [row.label, row.detail].filter(Boolean).join(' · ');
  if (quiet === '') return null;
  return (
    <span className="lp-it-s end">
      <span aria-hidden="true" data-live-dot={row.tone} className={`lp-dot ${row.tone}`} />
      {quiet}
    </span>
  );
}

function RowBody({ row }: { row: LiveRow }) {
  const { registry } = useShellServices();
  const icon = registry.modules.find((m) => m.id === row.module)?.icon;
  return (
    <>
      <Icon icon={iconFor(icon) ?? FileText} size={17} />
      <span className="lp-it-w">
        <span className="lp-it-t">{row.text}</span>
        <Quiet row={row} />
      </span>
    </>
  );
}

function RowLink({ row }: { row: LiveRow }): ReactNode {
  const title = [row.text, row.label, row.detail].filter(Boolean).join(' · ');
  if (row.ref) {
    return (
      <EntityLink refId={row.ref} className="lp-it-m" title={title}>
        <RowBody row={row} />
      </EntityLink>
    );
  }
  if (row.href) {
    return (
      // A module's in-app path: the route tree does not type it (as Needs you's targets).
      <Link to={row.href as never} className="lp-it-m" title={title}>
        <RowBody row={row} />
      </Link>
    );
  }
  return (
    <div className="lp-it-m" title={title}>
      <RowBody row={row} />
    </div>
  );
}

/**
 * Live now, opened from its word (mockup `lpLiveRow`; PRD-00 SHL-FR-146, plan E10, E13, Home Focus
 * D7): what is running in the project, from the modules' `homeLive` sources, ordered by rank, at most
 * five rows, each with its module's icon, its text and the quiet part with its dot. A row opens its
 * entity (a peek, as every entity link does) or its page. It waits for every source; a source that
 * fails is left out, and when nothing could be read it offers Retry (SHL-FR-100).
 */
export function LiveNowList({ live }: { live: LiveNowData }) {
  const { loading, failed, rows } = live;
  if (loading) return <ListLoading label="Loading what is running…" rows={2} />;
  if (live.unread) {
    return (
      <div className="lp-fold-state">
        <ErrorState
          title="Couldn't load what is running"
          onRetry={() => {
            for (const retry of failed) retry();
          }}
        />
      </div>
    );
  }
  if (rows.length === 0) return <p className="lp-none">Nothing is running right now.</p>;
  return (
    <ul className="lp-list">
      {rows.map((row) => (
        <li
          key={`${row.module}:${row.id}`}
          className="lp-it"
          data-live-row={`${row.module}:${row.id}`}
          data-ref={row.ref}
        >
          <RowLink row={row} />
        </li>
      ))}
    </ul>
  );
}
