import { Button } from '@wrapt/ui';
import type { LoopGroup } from '../list-model';
import { LoopRow } from './LoopRow';

/**
 * The left column (mockup `.list`): the groups (D6). *New loop* is in the view bar (D13).
 */
export function LoopList({
  groups,
  currentKey,
  total,
  loaded,
  status,
  onRetry,
}: {
  groups: readonly LoopGroup[];
  currentKey: string | undefined;
  total: number | undefined;
  loaded: number;
  status: 'pending' | 'error' | 'success';
  onRetry: () => void;
}) {
  return (
    <nav
      aria-label="Loops"
      className="min-h-0 overflow-y-auto border-b border-line bg-bg min-[860px]:border-r min-[860px]:border-b-0"
    >
      {status === 'pending' && (
        <div
          role="status"
          aria-label="Loading loops"
          className="mx-4 mt-4 h-24 animate-pulse rounded-md bg-sunken motion-reduce:animate-none"
        />
      )}
      {status === 'error' && (
        <div role="alert" className="flex flex-col items-start gap-2 px-4 py-4 text-sm text-fg-2">
          <span>Could not load the loops.</span>
          <Button size="sm" onClick={onRetry}>
            Try again
          </Button>
        </div>
      )}
      {groups.map((group) => (
        <div key={group.id} role="group" aria-label={group.label}>
          <div className="px-4 pt-3 pb-1 text-2xs font-medium tracking-eyebrow text-fg-3 uppercase">
            {group.label}
          </div>
          {group.items.map((item) => (
            <LoopRow key={item.key} item={item} selected={item.key === currentKey} />
          ))}
        </div>
      ))}
      {total !== undefined && (
        <p className="px-4 py-3 text-sm text-fg-3">
          Showing {loaded} of {total}
        </p>
      )}
    </nav>
  );
}
