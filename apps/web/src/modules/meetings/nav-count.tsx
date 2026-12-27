import { useQuery } from '@tanstack/react-query';
import { useProjectSlug } from '@/shell/sdk';
import { ACTION_ITEM_LIMIT, newActionItemsQuery } from './requests';

/**
 * The count after the Action items tab (mockup `.tab .n`, "N new"): the action items no one has
 * turned into a task yet, in the accent ink. It reads the suggested items the table reads, so the
 * bar and the screen share the request. Nothing is shown until the list has loaded, when there are
 * none, or when it cannot be read.
 */
export default function ActionItemsNavCount() {
  const project = useProjectSlug();
  const query = useQuery(newActionItemsQuery(project));
  if (query.data === undefined || query.data.items.length === 0) return null;
  const more = query.data.next_cursor !== null && query.data.items.length >= ACTION_ITEM_LIMIT;
  return (
    <span className="text-accent-ink">{`${String(query.data.items.length)}${more ? '+' : ''} new`}</span>
  );
}
