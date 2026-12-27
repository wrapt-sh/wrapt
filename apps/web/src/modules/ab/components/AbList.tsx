import type { ExperimentSummary } from '../types';
import type { AbSearch } from '../search-params';
import { AbRow } from './AbRow';

/** The list pane (mockup `.split > .list`): rows, or "No tests here.". */
export function AbList({
  rows,
  currentKey,
  search,
  status,
  onRetry,
  hasMore,
  loadingMore,
  onLoadMore,
}: {
  rows: readonly ExperimentSummary[];
  currentKey: string | undefined;
  search: AbSearch;
  status: 'pending' | 'error' | 'success';
  onRetry: () => void;
  hasMore: boolean;
  loadingMore: boolean;
  onLoadMore: () => void;
}) {
  return (
    <nav
      aria-label="A/B test list"
      className="min-h-0 overflow-y-auto border-line bg-bg max-[859px]:max-h-75 max-[859px]:border-b min-[860px]:border-r"
    >
      {status === 'pending' ? (
        <p role="status" className="px-4 py-7 text-center text-fg-3">
          Loading
        </p>
      ) : status === 'error' ? (
        <div role="alert" className="flex flex-col items-center gap-2 px-4 py-7 text-bad-ink">
          <p>The tests could not be loaded.</p>
          <button type="button" className="text-fg underline" onClick={onRetry}>
            Retry
          </button>
        </div>
      ) : rows.length === 0 ? (
        <p className="px-4 py-7 text-center text-fg-3">No tests here.</p>
      ) : (
        <>
          {rows.map((item) => (
            <AbRow key={item.key} item={item} selected={item.key === currentKey} search={search} />
          ))}
          {hasMore ? (
            <div className="flex justify-center px-4 py-3">
              <button
                type="button"
                className="text-md text-fg-2 underline hover:text-fg disabled:opacity-60"
                disabled={loadingMore}
                onClick={onLoadMore}
              >
                {loadingMore ? 'Loading…' : 'Load more'}
              </button>
            </div>
          ) : null}
        </>
      )}
    </nav>
  );
}
