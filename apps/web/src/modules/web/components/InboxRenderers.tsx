import { parseQueryKey } from '@wrapt/api-client/query';
import { buttonVariants } from '@wrapt/ui';
import { useQueryClient } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { Activity } from 'lucide-react';

/*
 * B7: the Inbox renderer of `web.tracking_anomaly`. The shell draws the severity bar and the
 * title (which names the property, the goal or event and the numbers); the item has no subject
 * entity because a goal is not a graph entity, so the renderer only offers the Events tab,
 * where the goal and the live stream are. The shell hands a renderer only the item id; the item's
 * `source_ref` (`property:<slug>`) names the website the alert is about, so the link opens that
 * website and not the default one.
 */

const itemsOf = (data: unknown): { id: string; source_ref?: string | null }[] => {
  if (typeof data !== 'object' || data === null) return [];
  const record = data as { items?: unknown; pages?: unknown };
  if (Array.isArray(record.items)) return record.items as { id: string }[];
  if (Array.isArray(record.pages)) return record.pages.flatMap(itemsOf);
  return [];
};

/** The property slug of the item with this id, from any Inbox list the shell holds. */
function usePropertyOf(id: string): string | undefined {
  const queryClient = useQueryClient();
  for (const query of queryClient.getQueryCache().findAll({
    predicate: (q) => {
      const key = parseQueryKey(q.queryKey);
      return key?.module === 'shell' && key.kind === 'list' && key.collection === 'inbox';
    },
  })) {
    const found = itemsOf(query.state.data).find((item) => item.id === id);
    if (found) return /^property:(.+)$/.exec(found.source_ref ?? '')?.[1];
  }
  return undefined;
}

/** The row sits in a clickable grid cell: a control inside it must not select the item. */
const stop = (event: { stopPropagation: () => void }) => {
  event.stopPropagation();
};

/** `web.tracking_anomaly`: a goal or key event far below its usual level; *Open events*. */
export function TrackingAnomaly({ id }: { id: string }) {
  const property = usePropertyOf(id);
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-2 text-sm text-fg-2">
      <Activity aria-hidden size={14} className="shrink-0 text-fg-3" />
      <Link
        to="/web"
        search={{ property, tab: 'events' }}
        className={buttonVariants({ size: 'sm' })}
        onClick={stop}
      >
        Open events
      </Link>
    </div>
  );
}
