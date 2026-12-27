import { buttonVariants } from '@wrapt/ui';
import { parseQueryKey } from '@wrapt/api-client/query';
import { useQueryClient } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { Activity } from 'lucide-react';

/*
 * The Inbox renderer of `product.tracking_degraded` (DT6b I4/I5, PA-FR-48). The shell draws the
 * severity bar and the title (the event, the namespace and the numbers); the item has no subject
 * entity, so the renderer reads the item's `source_ref` (`event:<namespace>:<event>`) from the
 * Inbox lists the shell holds and offers the event's definition in the Catalog.
 */

const itemsOf = (data: unknown): { id: string; source_ref?: string | null }[] => {
  if (typeof data !== 'object' || data === null) return [];
  const record = data as { items?: unknown; pages?: unknown };
  if (Array.isArray(record.items)) return record.items as { id: string }[];
  if (Array.isArray(record.pages)) return record.pages.flatMap(itemsOf);
  return [];
};

/** The `<namespace>/<event>` of the item with this id, from any Inbox list the shell holds. */
function useEventOf(id: string): string | undefined {
  const queryClient = useQueryClient();
  for (const query of queryClient.getQueryCache().findAll({
    predicate: (q) => {
      const key = parseQueryKey(q.queryKey);
      return key?.module === 'shell' && key.kind === 'list' && key.collection === 'inbox';
    },
  })) {
    const found = itemsOf(query.state.data).find((item) => item.id === id);
    const match = /^event:([^:]+):(.+)$/.exec(found?.source_ref ?? '');
    if (match) return `${match[1] ?? ''}/${match[2] ?? ''}`;
  }
  return undefined;
}

/** The row sits in a clickable grid cell: a control inside it must not select the item. */
const stop = (event: { stopPropagation: () => void }) => {
  event.stopPropagation();
};

/** `product.tracking_degraded`: a key event far below its usual level or breaking its definition. */
export function TrackingDegraded({ id }: { id: string }) {
  const event = useEventOf(id);
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-2 text-sm text-fg-2">
      <Activity aria-hidden size={14} className="shrink-0 text-fg-3" />
      <Link
        to="/product/catalog"
        search={event ? { event } : {}}
        className={buttonVariants({ size: 'sm' })}
        onClick={stop}
      >
        Open event
      </Link>
    </div>
  );
}
