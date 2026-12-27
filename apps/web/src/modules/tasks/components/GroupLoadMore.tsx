import { Button } from '@wrapt/ui';
import type { GroupPaging } from '../hooks/use-task-rows';

export function GroupLoadMore({ paging }: { paging: GroupPaging }) {
  return (
    <>
      {paging.error && (
        <p role="alert" className="text-sm text-bad-ink">
          {paging.error.message}{' '}
          <Button size="sm" onClick={paging.load}>
            Retry
          </Button>
        </p>
      )}
      {paging.more && (
        <Button size="sm" variant="ghost" disabled={paging.loading} onClick={paging.load}>
          {paging.loading ? 'Loading…' : 'Load more'}
        </Button>
      )}
    </>
  );
}
