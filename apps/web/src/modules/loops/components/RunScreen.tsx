import { toApiError } from '@wrapt/api-client/query';
import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useRunActivity } from '../hooks/useRunActivity';
import { useRuns } from '../hooks/useRuns';
import { loopEntityQuery, runEntityQuery } from '../requests';
import { RunPage } from './RunPage';

/**
 * `/loops/$key/runs/$run`: the run page with its loading, missing and error states. It watches the
 * loop's runs (`useRunActivity`) as the detail does, so a run that ends brings the loop's counts,
 * the list and the reviews up to date.
 */
export function RunScreen({ loopKey, run }: { loopKey: string; run: string }) {
  const number = /^[1-9]\d*$/.test(run) ? Number(run) : undefined;
  const ref = `${loopKey}/run-${run}`;
  const query = useQuery({
    ...runEntityQuery(ref, loopKey, number ?? 0),
    enabled: number !== undefined,
  });
  const loop = useQuery(loopEntityQuery(loopKey));
  const runs = useRuns(loopKey);
  useRunActivity(runs.latest, runs.ready);

  if (query.data && number !== undefined) {
    return (
      <RunPage
        key={ref}
        loopKey={loopKey}
        entity={query.data}
        loop={loop.data}
        changed={query.dataUpdatedAt}
      />
    );
  }
  if (number === undefined || query.isError) {
    const kind = number === undefined ? 'not_found' : toApiError(query.error).kind;
    const gone = kind === 'not_found' || kind === 'forbidden';
    return (
      <div role="alert" className="flex flex-col items-start gap-2 px-7 py-6 text-md text-fg-2">
        <b className="font-medium text-fg">
          {gone ? 'This run does not exist, or you cannot see it.' : 'Could not load this run.'}
        </b>
        {!gone && (
          <Button
            size="sm"
            onClick={() => {
              void query.refetch();
            }}
          >
            Try again
          </Button>
        )}
      </div>
    );
  }
  return (
    <div
      role="status"
      aria-label="Loading run"
      className="m-7 h-40 animate-pulse rounded-md bg-sunken motion-reduce:animate-none"
    />
  );
}
