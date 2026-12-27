import { Icon, Pill } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { Folder, Star, Upload } from 'lucide-react';
import { PersonAvatar, PersonName } from '@/shell/sdk';
import { accessLabel, folderOfBoard } from '../../list-model';
import type { BoardFolder, BoardRecord, TemplatePreview } from '../../types';
import { RelativeWhen } from '../format';
import { BoardThumb } from './BoardThumb';
import { CardMoveMenu } from './MoveToFolder';

/**
 * One board of the grid (mockup `.bd-card`): the thumbnail, the title with the star, the owner,
 * the last edit and the key. The title link covers the whole card; the star is a button of its
 * own above it (a button cannot sit inside a link). A starred board always shows its star, an
 * unstarred one shows it on hover and focus. With `folders`, a "..." (shown on hover and focus)
 * opens "Move to folder", and under All boards (`showFolder`) a pill names the board's folder.
 */
export function BoardCard({
  board,
  preview,
  onToggleStar,
  starDisabled,
  folders,
  showFolder,
}: {
  board: BoardRecord;
  preview: TemplatePreview | null | undefined;
  onToggleStar: (board: BoardRecord) => void;
  starDisabled?: boolean | undefined;
  /** The workspace folders; without them the card has no folder menu. */
  folders?: readonly BoardFolder[] | undefined;
  /** Show the folder pill (the list is not already narrowed to a folder). */
  showFolder?: boolean | undefined;
}) {
  const imported = board.source?.kind === 'miro';
  const folder =
    showFolder === true && folders !== undefined ? folderOfBoard(board, folders) : null;
  return (
    <article
      data-slot="board-card"
      className="group relative flex flex-col overflow-hidden rounded-md border border-line bg-surface text-left shadow-sm hover:border-line-2 hover:shadow-md focus-within:border-line-2"
    >
      <BoardThumb preview={preview} fileId={board.thumbnail_file_id} />
      {folders !== undefined && (
        <CardMoveMenu board={board} folders={folders} writeDisabled={starDisabled} />
      )}
      <div className="flex flex-col gap-1.5 px-3 pt-2.5 pb-3">
        <div className="flex items-center gap-1.5">
          <Link
            to="/boards/$key"
            params={{ key: board.key }}
            className="min-w-0 flex-1 truncate text-[13.5px] font-semibold outline-none after:absolute after:inset-0 after:content-[''] focus-visible:after:rounded-md focus-visible:after:ring-2 focus-visible:after:ring-accent"
          >
            {board.title}
          </Link>
          <button
            type="button"
            aria-pressed={board.starred}
            aria-label={board.starred ? `Unstar ${board.title}` : `Star ${board.title}`}
            disabled={starDisabled === true}
            onClick={() => {
              onToggleStar(board);
            }}
            className={
              board.starred
                ? 'relative z-10 grid cursor-pointer place-items-center text-warn disabled:cursor-default disabled:opacity-50'
                : 'relative z-10 grid cursor-pointer place-items-center text-fg-3 opacity-0 [@media(hover:none)]:opacity-100 hover:text-warn focus-visible:opacity-100 group-hover:opacity-100 disabled:cursor-default disabled:opacity-50'
            }
          >
            <Icon icon={Star} size={14} className={board.starred ? 'fill-current' : undefined} />
          </button>
        </div>
        <div className="flex items-center gap-2 text-xs">
          <PersonAvatar userId={board.owner_id} />
          <PersonName userId={board.owner_id} className="max-w-[40%] truncate text-fg-2" />
          <span className="min-w-0 truncate text-fg-3">
            Edited <RelativeWhen iso={board.updated_at} />
          </span>
          <span className="flex-1" />
          <span className="font-mono text-[11px] whitespace-nowrap text-fg-3">{board.key}</span>
        </div>
        {(imported || board.visibility === 'restricted' || folder !== null) && (
          <div className="flex items-center gap-2 text-xs">
            {imported && (
              <Pill variant="accent">
                <Icon icon={Upload} size={12} />
                Imported from Miro
              </Pill>
            )}
            {board.visibility === 'restricted' && <Pill variant="draft">{accessLabel(board)}</Pill>}
            {folder !== null && (
              <Pill>
                <Icon icon={Folder} size={12} />
                {folder.name}
              </Pill>
            )}
          </div>
        )}
      </div>
    </article>
  );
}
