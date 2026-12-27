import { cn } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { segmentsQuery } from '../api';
import { useSearchPatch } from '../hooks/useRevenueSearch';
import type { RevenueSearch } from '../search-params';

/**
 * The saved segments as chips (mockup `.chips`): pressing one applies it as `?segment=` to the
 * customer list and the movement lists, pressing it again clears it. Renders nothing while there
 * are no segments or the read has not answered.
 */
export function SegmentBar({ segment }: { segment: string | undefined }) {
  const patch = useSearchPatch<RevenueSearch>();
  const segments = useQuery(segmentsQuery());
  const items = segments.data?.items ?? [];
  if (items.length === 0) return null;
  return (
    <div role="group" aria-label="Saved segments" className="flex flex-wrap items-center gap-1.5">
      {items.map((item) => {
        const on = item.id === segment;
        return (
          <button
            key={item.id}
            type="button"
            aria-pressed={on}
            onClick={() => {
              patch({ segment: on ? undefined : item.id });
            }}
            className={cn(
              'inline-flex h-5.5 max-w-full cursor-pointer items-center rounded-md border border-line-2 bg-surface px-1.75 text-sm leading-none whitespace-nowrap text-fg hover:bg-hover',
              on && 'border-accent bg-accent-soft text-accent-ink',
            )}
          >
            {item.name}
          </button>
        );
      })}
    </div>
  );
}
