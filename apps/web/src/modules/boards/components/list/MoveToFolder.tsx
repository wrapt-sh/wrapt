import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  Menu,
  MenuContent,
  MenuGroup,
  MenuGroupLabel,
  MenuItem,
  MenuSeparator,
  MenuShortcut,
  MenuTrigger,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Check, Folder, MoreHorizontal, X } from 'lucide-react';
import { useCurrentProject } from '@/shell/sdk';
import { useMoveBoard } from '../../folder-actions';
import { foldersQuery } from '../../requests';
import type { BoardFolder, BoardRecord } from '../../types';

/** Who may file a board: its editors and owner (the server decides; this only greys the entries). */
export function canMove(board: Pick<BoardRecord, 'my_role'>): boolean {
  return board.my_role === 'editor' || board.my_role === 'owner';
}

type Movable = Pick<BoardRecord, 'key' | 'version' | 'title' | 'folder_id' | 'my_role'>;

/**
 * The entries of "Move to folder" (mockup `.bd-mv`): a header, each folder with a check on the
 * board's own, a separator and No folder. Used in a menu.
 */
function MoveEntries({
  board,
  folders,
  disabled,
  onMove,
}: {
  board: Movable;
  folders: readonly BoardFolder[];
  disabled: boolean;
  onMove: (folder: BoardFolder | null) => void;
}) {
  const current = board.folder_id ?? null;
  return (
    <>
      <MenuGroup aria-label="Move to folder">
        <MenuGroupLabel>Move to folder</MenuGroupLabel>
        {folders.length === 0 && <p className="px-2 py-1.5 text-sm text-fg-3">No folders yet.</p>}
        {folders.map((folder) => (
          <MenuItem
            key={folder.id}
            disabled={disabled}
            aria-current={current === folder.id ? 'true' : undefined}
            onClick={() => {
              onMove(folder);
            }}
          >
            <Icon icon={Folder} size={14} />
            <span className="min-w-0 truncate">{folder.name}</span>
            {current === folder.id && (
              <MenuShortcut className="text-accent-ink">
                <Icon icon={Check} size={14} />
              </MenuShortcut>
            )}
          </MenuItem>
        ))}
      </MenuGroup>
      <MenuSeparator />
      <MenuItem
        disabled={disabled}
        aria-current={current === null ? 'true' : undefined}
        onClick={() => {
          onMove(null);
        }}
      >
        <Icon icon={X} size={14} />
        <span>No folder</span>
        {current === null && (
          <MenuShortcut className="text-accent-ink">
            <Icon icon={Check} size={14} />
          </MenuShortcut>
        )}
      </MenuItem>
    </>
  );
}

/**
 * The "..." of a card (mockup `.bd-cdots`): it shows on hover, on focus and while open, and opens
 * "Move to folder". It sits above the card's title link.
 */
export function CardMoveMenu({
  board,
  folders,
  writeDisabled,
}: {
  board: Movable;
  folders: readonly BoardFolder[];
  writeDisabled?: boolean | undefined;
}) {
  const mover = useMoveBoard();
  return (
    <Menu>
      <MenuTrigger
        aria-label={`Board menu: ${board.title}`}
        title="Move to folder"
        className="absolute top-2 right-2 z-10 grid size-6 cursor-pointer place-items-center rounded-sm border border-line-control bg-surface text-fg-2 opacity-0 [@media(hover:none)]:opacity-100 outline-none group-hover:opacity-100 hover:text-fg focus-visible:opacity-100 focus-visible:ring-2 focus-visible:ring-accent data-popup-open:opacity-100"
      >
        <Icon icon={MoreHorizontal} size={14} />
      </MenuTrigger>
      <MenuContent align="end" aria-label="Move to folder" className="min-w-48">
        <MoveEntries
          board={board}
          folders={folders}
          disabled={writeDisabled === true || mover.pending || !canMove(board)}
          onMove={(folder) => {
            if ((folder?.id ?? null) === (board.folder_id ?? null)) return;
            mover.move(board, folder);
          }}
        />
      </MenuContent>
    </Menu>
  );
}

/**
 * Move to folder from the board menu of the canvas: a dialog with the same choices, since the
 * board menu has no submenu. The folders are read when it opens.
 */
export function MoveToFolderDialog({ board, onClose }: { board: Movable; onClose: () => void }) {
  const project = useCurrentProject()?.slug;
  const folders = useQuery(foldersQuery(project));
  const mover = useMoveBoard();
  const current = board.folder_id ?? null;
  const choose = (folder: BoardFolder | null): void => {
    if ((folder?.id ?? null) === current) {
      onClose();
      return;
    }
    mover.move(board, folder, onClose);
  };
  const rows: { id: string | null; name: string; folder: BoardFolder | null }[] = [
    ...(folders.data?.items ?? []).map((f) => ({ id: f.id, name: f.name, folder: f })),
    { id: null, name: 'No folder', folder: null },
  ];
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Move to folder</DialogTitle>
          <DialogDescription>Choose where “{board.title}” is filed.</DialogDescription>
        </DialogHeader>
        <DialogBody>
          {folders.isPending && (
            <p role="status" className="text-fg-3">
              Loading folders…
            </p>
          )}
          {folders.isError && (
            <p role="alert" className="text-fg-2">
              Could not load the folders.{' '}
              <button
                type="button"
                className="underline"
                onClick={() => {
                  void folders.refetch();
                }}
              >
                Retry
              </button>
            </p>
          )}
          {folders.isSuccess && (
            <div role="group" aria-label="Folders" className="flex flex-col gap-0.5">
              {rows.map((row) => (
                <button
                  key={row.id ?? 'none'}
                  type="button"
                  disabled={mover.pending || !canMove(board)}
                  aria-pressed={current === row.id}
                  onClick={() => {
                    choose(row.folder);
                  }}
                  className="flex h-control cursor-pointer items-center gap-2 rounded-sm px-2 text-md text-fg outline-none hover:bg-hover focus-visible:ring-2 focus-visible:ring-accent disabled:cursor-default disabled:opacity-50"
                >
                  <Icon icon={row.id === null ? X : Folder} size={14} className="text-fg-3" />
                  <span className="min-w-0 flex-1 truncate text-left">{row.name}</span>
                  {current === row.id && (
                    <Icon icon={Check} size={14} className="text-accent-ink" />
                  )}
                </button>
              ))}
            </div>
          )}
        </DialogBody>
        <DialogFooter>
          <Button type="button" variant="ghost" onClick={onClose}>
            Cancel
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
