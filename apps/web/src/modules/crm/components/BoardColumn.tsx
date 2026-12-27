import { Button, Icon } from '@wrapt/ui';
import { Plus } from 'lucide-react';
import type { ColumnView } from './board-model';

export interface BoardColumnFooterProps {
  column: Pick<ColumnView, 'key' | 'name' | 'kind' | 'cards'>;
  /** A page of this column is being fetched. */
  loading?: boolean;
  error?: string | undefined;
  /** The column has more cards than were fetched (`next_cursor`). */
  hasMore: boolean;
  onShowMore: () => void;
  /** "+ Add" opens the New company dialog with this stage. */
  onAdd?: (() => void) | undefined;
}

/**
 * The end of a column: the empty state, "Show more" while the column has another page
 * and "+ Add" (CRM-FR-04) on the open stages.
 */
export function BoardColumn({
  column,
  loading = false,
  error,
  hasMore,
  onShowMore,
  onAdd,
}: BoardColumnFooterProps) {
  return (
    <div className="space-y-1 text-sm text-fg-2">
      {column.cards.length === 0 && !hasMore && (
        <p className="px-2 py-4 text-center text-fg-2">No companies</p>
      )}
      {error && (
        <p role="alert" className="px-1 text-bad-ink">
          {error}
        </p>
      )}
      {hasMore && (
        <Button size="sm" className="w-full" disabled={loading} onClick={onShowMore}>
          {loading ? 'Loading…' : 'Show more'}
        </Button>
      )}
      {onAdd && (
        <Button
          size="sm"
          variant="ghost"
          className="w-full justify-start text-fg-2"
          aria-label={`Add a company to ${column.name}`}
          onClick={onAdd}
        >
          <Icon icon={Plus} size={14} />
          Add
        </Button>
      )}
    </div>
  );
}
