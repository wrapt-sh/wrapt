import { Icon } from '@wrapt/ui';
import { PanelsTopLeft } from 'lucide-react';
import { PersonName, useEntity, type RefComponentProps } from '@/shell/sdk';
import { When } from './components/format';
import { BoardThumb } from './components/list/BoardThumb';
import type { BoardRecord } from './types';

/** The chip's glyph: the boards icon (a board has no status). */
export function BoardChipIcon() {
  return <Icon icon={PanelsTopLeft} size={12} />;
}

/**
 * The board behind a ref, from the entity query only. A cached list row is the query's placeholder
 * and is replaced by the full record as the board screen does.
 */
function useBoard(refId: string): { board: BoardRecord | undefined; failed: boolean } {
  const query = useEntity(refId);
  const board = query.isPlaceholderData ? undefined : (query.data as BoardRecord | undefined);
  return { board, failed: query.isError };
}

/** The title, the owner, the edited time and how many items it holds. */
function BoardSummary({ board, peek }: { board: BoardRecord; peek: boolean }) {
  return (
    <div className={peek ? 'flex flex-col gap-3' : 'flex flex-col gap-1.5'}>
      <p className="text-md font-medium">{board.title}</p>
      <p className="text-sm text-fg-2">
        Owner <PersonName userId={board.owner_id} /> · Edited <When iso={board.updated_at} />
      </p>
      <p className="text-sm text-fg-2">
        {board.item_count === 1 ? '1 item' : `${String(board.item_count)} items`}
      </p>
    </div>
  );
}

/** The peek body (the drawer's header has the ref and "Open full page"). */
export function BoardPeek({ refId }: RefComponentProps) {
  const { board, failed } = useBoard(refId);
  if (failed) return <p className="text-md text-fg-2">Could not load this board.</p>;
  if (!board) return <p className="text-md text-fg-2">Loading…</p>;
  return <BoardSummary board={board} peek />;
}

/** The hover card body: the board's picture (when it has one) above the title, owner and edit time. */
export function BoardHoverCard({ refId }: RefComponentProps) {
  const { board, failed } = useBoard(refId);
  if (failed) return <p className="text-sm text-fg-2">Could not load this board.</p>;
  if (!board) return <p className="text-sm text-fg-2">Loading…</p>;
  const fileId = board.thumbnail_file_id;
  return (
    <div className="flex flex-col gap-2">
      {fileId !== undefined && fileId !== null && (
        <div className="overflow-hidden rounded-sm border border-line">
          <BoardThumb fileId={fileId} />
        </div>
      )}
      <BoardSummary board={board} peek={false} />
    </div>
  );
}
