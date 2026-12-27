import { useQuery } from '@tanstack/react-query';
import { Link, useNavigate } from '@tanstack/react-router';
import { useEffect, useMemo, useRef, type ReactNode } from 'react';
import { Pill } from '@wrapt/ui';
import { useFillViewport, ViewBarSlot } from '@/shell/sdk';
import { sortFlags } from '../flags-model';
import { flagListQuery } from '../requests';
import { TAB_CLASS } from './AbLayout';

/**
 * The flags frame: the same split as the tests (a list column of 280 to 340 px and the detail
 * beside it), with the view bar's *Tests* and *Flags* links. The mockup has no flags view, so the
 * rows reuse the test list's two-line pattern: the key and slug, then the state.
 */
export function FlagsLayout({
  currentKey,
  landing = false,
  children,
}: {
  currentKey?: string | undefined;
  /** On `/ab/flags` the frame opens the first flag once the list has loaded. */
  landing?: boolean;
  children?: ReactNode;
}) {
  const frame = useRef<HTMLDivElement>(null);
  useFillViewport(frame, '--ab-h');
  const navigate = useNavigate();
  const list = useQuery(flagListQuery());
  const flags = useMemo(() => sortFlags(list.data?.items ?? []), [list.data]);
  const killed = flags.filter((f) => f.killed && f.state === 'active').length;
  const first = flags[0]?.key;
  useEffect(() => {
    if (landing && first !== undefined) {
      void navigate({ to: '/ab/flags/$ref', params: { ref: first }, replace: true });
    }
  }, [landing, first, navigate]);

  return (
    <div
      ref={frame}
      className="grid min-h-0 grid-cols-1 min-[860px]:h-(--ab-h) min-[860px]:grid-cols-[minmax(280px,340px)_minmax(0,1fr)]"
    >
      <ViewBarSlot placement="tabs">
        <nav aria-label="A/B sections" className="flex items-center gap-1 py-1">
          <Link to="/ab" className={TAB_CLASS}>
            Tests
          </Link>
          <Link to="/ab/flags" className={TAB_CLASS} aria-current="page">
            Flags
          </Link>
        </nav>
      </ViewBarSlot>
      <ViewBarSlot placement="end">
        <p className="min-w-0 max-w-[50vw] truncate text-sm text-fg-3 max-[1120px]:hidden">
          {list.status === 'success'
            ? `${String(flags.filter((f) => f.state === 'active').length)} active${killed > 0 ? ` · ${String(killed)} with the kill switch on` : ''}`
            : ''}
        </p>
      </ViewBarSlot>
      <nav
        aria-label="Flag list"
        className="min-h-0 overflow-y-auto border-line bg-bg max-[859px]:max-h-75 max-[859px]:border-b min-[860px]:border-r"
      >
        {list.status === 'pending' ? (
          <p role="status" className="px-4 py-7 text-center text-fg-3">
            Loading
          </p>
        ) : list.status === 'error' ? (
          <div role="alert" className="flex flex-col items-center gap-2 px-4 py-7 text-bad-ink">
            <p>The flags could not be loaded.</p>
            <button
              type="button"
              className="text-fg underline"
              onClick={() => {
                void list.refetch();
              }}
            >
              Retry
            </button>
          </div>
        ) : flags.length === 0 ? (
          <p className="px-4 py-7 text-center text-fg-3">No flags yet.</p>
        ) : (
          flags.map((f) => (
            <Link
              key={f.key}
              to="/ab/flags/$ref"
              params={{ ref: f.key }}
              aria-current={f.key === currentKey ? 'page' : undefined}
              data-flag-key={f.key}
              className="group/row flex w-full min-w-0 flex-col gap-1 border-l-2 border-l-transparent px-4 py-2.5 text-left hover:bg-hover aria-[current=page]:bg-selected"
            >
              <span className="flex min-w-0 items-center gap-2">
                <span className="font-mono text-xs font-medium text-fg-3 tabular-nums">
                  {f.key}
                </span>
                <span className="min-w-0 flex-1 truncate font-medium">{f.slug}</span>
              </span>
              <span className="flex min-w-0 flex-wrap items-center gap-2 text-sm text-fg-3 group-aria-[current=page]/row:text-fg-2">
                {f.state === 'archived' ? <Pill variant="idle">Archived</Pill> : null}
                {f.killed && f.state === 'active' ? (
                  <Pill variant="rec">Kill switch on</Pill>
                ) : null}
                <span>{f.flag_type}</span>
                {f.experiments.length > 0 ? (
                  <span>{`${String(f.experiments.length)} ${f.experiments.length === 1 ? 'test' : 'tests'}`}</span>
                ) : null}
              </span>
            </Link>
          ))
        )}
      </nav>
      <div className="min-h-0 min-w-0 overflow-y-auto">{children}</div>
    </div>
  );
}
