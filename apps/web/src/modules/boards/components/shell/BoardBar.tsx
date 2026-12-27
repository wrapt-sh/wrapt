import type { SaveState } from '@wrapt/editor/provider';
import { Button, Icon } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { MoreHorizontal, Star } from 'lucide-react';
import type { ReactNode } from 'react';
import type { BoardRecord } from '../../types';
import { AccessChip } from './AccessChip';
import { BoardTitle } from './BoardTitle';
import { SaveIndicator } from './SaveIndicator';

/**
 * The board's page bar (mockup `.page-bar.bd-bar`): the breadcrumb with the title and the access
 * chip, the save state, then people, Share, the star and the board menu. `avatars` is the slot of
 * the presence avatars (T6); `onShare` opens the sharing dialog (T6) and `menu` is the board menu
 * button (T5); Share is disabled until `onShare` is given.
 */
export function BoardBar({
  board,
  saveState,
  leaving,
  onDevice = false,
  canRename,
  onRename,
  onToggleStar,
  starDisabled,
  avatars,
  onShare,
  frames,
  comments,
  menu,
  compact = false,
}: {
  board: BoardRecord;
  saveState: SaveState;
  leaving: boolean;
  /** The device store holds the changes now (see `SaveIndicator`). */
  onDevice?: boolean;
  canRename: boolean;
  onRename: (title: string) => void;
  onToggleStar: () => void;
  starDisabled: boolean;
  avatars?: ReactNode;
  onShare?: () => void;
  /** Present and the frame panel switch (the frame parts of the bar). */
  frames?: ReactNode;
  /** The header's Comments button (not given to viewers, who have comments off). */
  comments?: ReactNode;
  menu?: ReactNode;
  /** Phone (OS3e): back and title only; the board is view only there (mockup `.bd-bar`). */
  compact?: boolean;
}) {
  return (
    <div
      data-slot="board-bar"
      className={`bd-bar flex h-11 flex-none items-center gap-3 border-b border-line bg-bg ${compact ? 'overflow-x-auto pr-2 pl-3' : 'pr-3 pl-5'}`}
    >
      <div className="flex min-w-0 items-center gap-1.5 text-[13px] text-fg-3">
        <nav aria-label="Breadcrumbs" className="flex min-w-0 items-center gap-1.5">
          <Link to="/boards" className="shrink-0 hover:text-fg">
            Boards
          </Link>
          <span aria-hidden="true" className="text-line-2">
            /
          </span>
          <BoardTitle title={board.title} editable={canRename} onSave={onRename} />
        </nav>
        {compact ? null : (
          <>
            <AccessChip board={board} onClick={onShare} />
            <SaveIndicator state={saveState} leaving={leaving} onDevice={onDevice} />
          </>
        )}
      </div>
      {compact ? null : (
        <div className="ml-auto flex flex-none items-center gap-0.5">
          {avatars}
          {comments}
          <Button
            variant="ghost"
            size="sm"
            className="h-6 px-2 text-fg-2"
            disabled={onShare === undefined}
            onClick={onShare}
          >
            Share
          </Button>
          {frames}
          <Button
            variant="ghost"
            size="icon-sm"
            className="size-6 min-w-0 text-fg-3 hover:text-fg"
            aria-label={board.starred ? 'Unstar board' : 'Star board'}
            aria-pressed={board.starred}
            title={board.starred ? 'Unstar' : 'Star'}
            disabled={starDisabled}
            onClick={onToggleStar}
          >
            <Icon icon={Star} size={14} className={board.starred ? 'fill-current text-warn' : ''} />
          </Button>
          {menu ?? (
            <Button
              variant="ghost"
              size="icon-sm"
              className="size-6 min-w-0 text-fg-3"
              aria-label="Board menu"
              title="Export, versions, save as template"
              disabled
            >
              <Icon icon={MoreHorizontal} size={14} />
            </Button>
          )}
        </div>
      )}
    </div>
  );
}
