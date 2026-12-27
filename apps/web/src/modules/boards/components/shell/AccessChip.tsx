import { Icon } from '@wrapt/ui';
import { ChevronDown, Globe, Lock } from 'lucide-react';
import type { BoardRecord, BoardRole } from '../../types';

const CAN: Record<BoardRole, string> = {
  viewer: 'can view',
  commenter: 'can comment',
  editor: 'can edit',
  owner: 'can edit',
};

/** The chip's words: "Workspace · can edit" or "Restricted" (mockup `.access`). */
export function accessChipLabel(board: Pick<BoardRecord, 'visibility' | 'org_role'>): string {
  return board.visibility === 'restricted' ? 'Restricted' : `Workspace · ${CAN[board.org_role]}`;
}

/** Who can open the board, as a button that opens the sharing dialog (T6). */
export function AccessChip({
  board,
  onClick,
}: {
  board: Pick<BoardRecord, 'visibility' | 'org_role'>;
  onClick?: (() => void) | undefined;
}) {
  const restricted = board.visibility === 'restricted';
  return (
    <button
      type="button"
      data-slot="access-chip"
      title="Who can open this board"
      disabled={onClick === undefined}
      onClick={onClick}
      className="ml-1.5 inline-flex items-center gap-1 rounded-md px-1.5 py-[3px] text-[12.5px] whitespace-nowrap text-fg-3 enabled:cursor-pointer enabled:hover:bg-hover enabled:hover:text-fg-2"
    >
      <Icon icon={restricted ? Lock : Globe} size={14} />
      {accessChipLabel(board)}
      <Icon icon={ChevronDown} size={12} />
    </button>
  );
}
