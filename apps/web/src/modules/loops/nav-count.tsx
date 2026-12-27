import { useQuery } from '@tanstack/react-query';
import { useCurrentProject } from '@/shell/sdk';
import { loopListQuery } from './requests';

/**
 * The count after the Loops tab in the Threads view bar (D10, mockup `.tab .n`): "5 to review"
 * in the accent ink while results wait for review, else the number of loops. The view bar draws it
 * inside the tab's count span (mono 11 px, `text-fg-2`), as it draws the Threads tabs' own counts.
 * It reads the list the Loops screen reads, so the bar and the screen agree and the request is
 * shared. Nothing is shown until the list has loaded, or when it cannot be read.
 */
export default function LoopsNavCount() {
  const query = useQuery(loopListQuery(useCurrentProject()?.slug));
  if (query.data === undefined) return null;
  const waiting = query.data.items.reduce((sum, loop) => sum + loop.pending_reviews, 0);
  if (waiting > 0) return <span className="text-accent-ink">{`${String(waiting)} to review`}</span>;
  return <span>{String(query.data.total ?? query.data.items.length)}</span>;
}
