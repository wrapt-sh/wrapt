import { toApiError } from '@wrapt/api-client/query';
import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { loopEntityQuery } from '../requests';
import type { LoopSearch } from '../search-params';
import { LoopDetail } from './LoopDetail';

/** `/loops/$key`: the loop's detail pane, with its loading, missing and error states. */
export function LoopScreen({ loopKey }: { loopKey: string; search?: LoopSearch }) {
  const query = useQuery(loopEntityQuery(loopKey));
  if (query.data) return <LoopDetail key={query.data.key} entity={query.data} />;
  if (query.isError) {
    const kind = toApiError(query.error).kind;
    const gone = kind === 'not_found' || kind === 'forbidden';
    return (
      <div role="alert" className="flex flex-col items-start gap-2 px-7 py-6 text-md text-fg-2">
        <b className="font-medium text-fg">
          {gone ? 'This loop does not exist, or you cannot see it.' : 'Could not load this loop.'}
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
      aria-label="Loading loop"
      className="m-7 h-40 animate-pulse rounded-md bg-sunken motion-reduce:animate-none"
    />
  );
}
