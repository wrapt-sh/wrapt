import { Button } from '@wrapt/ui';
import { Link, useNavigate } from '@tanstack/react-router';
import { errorClassText, fmtWhen, formatDuration } from '../format';
import type { RunsState } from '../hooks/useRuns';
import type { Run } from '../types';
import { RefText } from './RefText';
import { RunPill } from './RunPill';

const took = (run: Run): string =>
  run.started_at && run.finished_at
    ? formatDuration(Date.parse(run.finished_at) - Date.parse(run.started_at))
    : '–';

/** The Summary cell: the one-line summary with chips, the owner's-only note, or the error words. */
function Summary({ run }: { run: Run }) {
  if (run.content_restricted) return <span className="text-fg-3">Visible to the owner</span>;
  if (run.summary) return <RefText text={run.summary} />;
  if (run.error_class) return <span className="text-fg-2">{errorClassText(run.error_class)}</span>;
  return <span className="text-fg-3">–</span>;
}

/**
 * Run history (mockup `.tbl`, D7): When, Result, Summary, Took. A row opens the run page. With no
 * runs yet it says when the next one is, or that the loop runs only when started.
 */
export function RunHistory({
  runs,
  empty,
}: {
  runs: RunsState;
  /** What to say with no runs: "Next run Oct 27 11:00", "Runs only when started", "No runs yet". */
  empty: string;
}) {
  const navigate = useNavigate();
  return (
    <div className="flex flex-col gap-2.5">
      <div className="flex items-center gap-2">
        <h3 className="text-md font-semibold">Run history</h3>
      </div>
      {runs.status === 'pending' ? (
        <div
          role="status"
          aria-label="Loading runs"
          className="h-24 animate-pulse rounded-lg bg-sunken motion-reduce:animate-none"
        />
      ) : runs.status === 'error' ? (
        <p role="alert" className="text-sm text-fg-2">
          Could not load the runs.
        </p>
      ) : runs.runs.length === 0 ? (
        <p className="text-sm text-fg-3">{empty}</p>
      ) : (
        <div className="overflow-x-auto rounded-lg border border-line bg-surface shadow-sm">
          <table aria-label="Run history" className="w-full border-collapse text-[12.5px]">
            <thead>
              <tr className="text-left text-[11.5px] font-medium text-fg-3">
                <th className="border-b border-line px-2.5 py-1.5 font-medium whitespace-nowrap">
                  When
                </th>
                <th className="border-b border-line px-2.5 py-1.5 font-medium whitespace-nowrap">
                  Result
                </th>
                <th className="border-b border-line px-2.5 py-1.5 font-medium whitespace-nowrap">
                  Summary
                </th>
                <th className="border-b border-line px-2.5 py-1.5 text-right font-medium whitespace-nowrap">
                  Took
                </th>
              </tr>
            </thead>
            <tbody>
              {runs.runs.map((run) => (
                <tr
                  key={run.number}
                  data-run={run.number}
                  className="cursor-pointer border-b border-line last:border-b-0 hover:bg-hover"
                  onClick={(event) => {
                    if ((event.target as HTMLElement).closest('a,button')) return;
                    void navigate({
                      to: '/loops/$key/runs/$run',
                      params: { key: run.loop_key, run: String(run.number) },
                    });
                  }}
                >
                  <td className="px-2.5 py-2 whitespace-nowrap text-fg-2">
                    <Link
                      to="/loops/$key/runs/$run"
                      params={{ key: run.loop_key, run: String(run.number) }}
                      className="hover:underline"
                    >
                      {fmtWhen(run.queued_at)}
                    </Link>
                  </td>
                  <td className="px-2.5 py-2">
                    <RunPill status={run.status} />
                  </td>
                  <td className="px-2.5 py-2">
                    <Summary run={run} />
                  </td>
                  <td className="px-2.5 py-2 text-right text-fg-2 tabular-nums">{took(run)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {runs.more && (
        <div>
          <Button size="sm" onClick={runs.showMore} disabled={runs.loadingMore}>
            Show more
          </Button>
        </div>
      )}
    </div>
  );
}
