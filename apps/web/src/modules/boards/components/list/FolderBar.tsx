import { newIdempotencyKey } from '@wrapt/api-client/query';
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
  Input,
  Menu,
  MenuContent,
  MenuItem,
  MenuTrigger,
} from '@wrapt/ui';
import { Folder, MoreHorizontal, Pencil, Plus, X } from 'lucide-react';
import { useId, useState, type SyntheticEvent } from 'react';
import {
  folderNameError,
  useCreateFolder,
  useDeleteFolder,
  useRenameFolder,
} from '../../folder-actions';
import {
  FOLDER_NAME_MAX,
  folderNameProblem,
  type FolderChip,
  type FolderChoice,
} from '../../list-model';
import type { BoardFolder } from '../../types';

const CHIP =
  'relative inline-flex h-[26px] items-center rounded-sm border text-[12.5px] font-medium whitespace-nowrap';
const CHIP_IDLE = 'border-line-2 bg-surface text-fg-2 hover:bg-hover hover:text-fg';
const CHIP_ON = 'border-accent bg-accent-soft text-accent-ink';
const CHIP_MAIN =
  'inline-flex h-full cursor-pointer items-center gap-1.5 rounded-[inherit] px-2.25 text-inherit outline-none focus-visible:ring-2 focus-visible:ring-accent';

/**
 * The folder bar of the Boards list (mockup `.bd-fbar`): All boards, one chip per folder with its
 * count and a "..." menu (Rename, Delete folder), No folder, and a dashed "New folder" chip. A
 * folder is shared by the whole workspace; Rename and Delete ask in a dialog. Hidden on the
 * Templates filter by the list.
 */
export function FolderBar({
  folders,
  chips,
  value,
  onChange,
  writeDisabled,
  writeLabel,
}: {
  folders: readonly BoardFolder[];
  chips: readonly FolderChip[];
  value: FolderChoice;
  onChange: (choice: FolderChoice) => void;
  /** Offline or read-only maintenance: the writes are off. */
  writeDisabled?: boolean | undefined;
  writeLabel?: string | null | undefined;
}) {
  const [dialog, setDialog] = useState<
    { kind: 'new' } | { kind: 'rename'; id: string } | { kind: 'delete'; id: string } | null
  >(null);
  const close = (): void => {
    setDialog(null);
  };
  const target =
    dialog === null || dialog.kind === 'new' ? undefined : folders.find((f) => f.id === dialog.id);
  const disabled = writeDisabled === true;

  return (
    <>
      <div role="group" aria-label="Folders" className="flex flex-wrap items-center gap-1.5">
        {chips.map((chip) => {
          const on = chip.value === value;
          const folder = chip.menu ? folders.find((f) => f.id === chip.value) : undefined;
          return (
            <span key={chip.value} className={`${CHIP} ${on ? CHIP_ON : CHIP_IDLE}`}>
              <button
                type="button"
                aria-pressed={on}
                onClick={() => {
                  onChange(chip.value);
                }}
                className={CHIP_MAIN}
              >
                <Icon icon={Folder} size={14} className={on ? 'text-inherit' : 'text-fg-3'} />
                <span>{chip.label}</span>
                {/* A space for the accessible name ("Planning 2"); flex drops it from the layout. */}
                {chip.count !== null && ' '}
                {chip.count !== null && (
                  <span
                    className={`text-[11.5px] tabular-nums ${on ? 'text-inherit' : 'text-fg-3'}`}
                  >
                    {chip.count}
                  </span>
                )}
              </button>
              {folder !== undefined && (
                <Menu>
                  <MenuTrigger
                    aria-label={`Folder menu: ${folder.name}`}
                    className="-ml-1.5 grid h-full w-5.5 cursor-pointer place-items-center rounded-r-sm text-fg-3 outline-none hover:bg-hover hover:text-fg focus-visible:ring-2 focus-visible:ring-accent data-popup-open:bg-hover data-popup-open:text-fg"
                  >
                    <Icon icon={MoreHorizontal} size={14} />
                  </MenuTrigger>
                  <MenuContent align="start" aria-label="Folder">
                    <MenuItem
                      disabled={disabled}
                      onClick={() => {
                        setDialog({ kind: 'rename', id: folder.id });
                      }}
                    >
                      <Icon icon={Pencil} size={14} />
                      Rename
                    </MenuItem>
                    <MenuItem
                      disabled={disabled}
                      className="text-bad"
                      onClick={() => {
                        setDialog({ kind: 'delete', id: folder.id });
                      }}
                    >
                      <Icon icon={X} size={14} />
                      Delete folder
                    </MenuItem>
                  </MenuContent>
                </Menu>
              )}
            </span>
          );
        })}
        <button
          type="button"
          disabled={disabled}
          title={writeLabel ?? undefined}
          onClick={() => {
            setDialog({ kind: 'new' });
          }}
          className={`${CHIP} ${CHIP_IDLE} cursor-pointer gap-1.5 border-dashed px-2.25 text-fg-3 outline-none focus-visible:ring-2 focus-visible:ring-accent disabled:cursor-default disabled:opacity-50`}
        >
          <Icon icon={Plus} size={14} />
          New folder
        </button>
      </div>
      {dialog?.kind === 'new' && (
        <FolderNameDialog
          folders={folders}
          onClose={close}
          onSaved={(folder) => {
            onChange(folder.id);
          }}
        />
      )}
      {dialog?.kind === 'rename' && target !== undefined && (
        <FolderNameDialog folders={folders} folder={target} onClose={close} />
      )}
      {dialog?.kind === 'delete' && target !== undefined && (
        <DeleteFolderDialog
          folder={target}
          onClose={close}
          onDeleted={(folder) => {
            if (value === folder.id) onChange('all');
          }}
        />
      )}
    </>
  );
}

/** New folder / Rename folder (mockup `MODALS.boardFolder`): one Name field, at most 80 characters. */
export function FolderNameDialog({
  folders,
  folder,
  onClose,
  onSaved,
}: {
  folders: readonly BoardFolder[];
  /** The folder being renamed; none for a new folder. */
  folder?: BoardFolder | undefined;
  onClose: () => void;
  onSaved?: ((folder: BoardFolder) => void) | undefined;
}) {
  const id = useId();
  const [name, setName] = useState(folder?.name ?? '');
  const [shown, setShown] = useState(false);
  const [refused, setRefused] = useState<string | null>(null);
  const create = useCreateFolder((created) => {
    onSaved?.(created);
    onClose();
  });
  const rename = useRenameFolder(onClose);
  const pending = create.isPending || rename.isPending;
  const local = folderNameProblem(name, folders, folder?.id ?? null);
  const problem = refused ?? (shown ? local : null);

  const submit = (event: SyntheticEvent): void => {
    event.preventDefault();
    setShown(true);
    setRefused(null);
    if (local !== null || pending) return;
    const idempotencyKey = newIdempotencyKey();
    const trimmed = name.trim();
    const onError = (error: unknown): void => {
      setRefused(folderNameError(error));
    };
    if (folder === undefined) create.mutate({ name: trimmed, idempotencyKey }, { onError });
    else rename.mutate({ folder, name: trimmed, idempotencyKey }, { onError });
  };

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <form onSubmit={submit} noValidate className="contents">
          <DialogHeader>
            <DialogTitle>{folder === undefined ? 'New folder' : 'Rename folder'}</DialogTitle>
            <DialogDescription>Folders are shared by everyone in the workspace.</DialogDescription>
          </DialogHeader>
          <DialogBody>
            <div className="flex flex-col gap-1.5">
              <label htmlFor={`${id}-name`} className="text-sm font-medium text-fg-2">
                Name
              </label>
              <Input
                id={`${id}-name`}
                // eslint-disable-next-line jsx-a11y/no-autofocus -- the modal's only field takes focus when it opens
                autoFocus
                autoComplete="off"
                maxLength={FOLDER_NAME_MAX}
                placeholder="Folder name"
                value={name}
                aria-invalid={problem !== null}
                aria-describedby={problem === null ? undefined : `${id}-problem`}
                onChange={(event) => {
                  setName(event.target.value);
                  setRefused(null);
                }}
              />
              {problem !== null && (
                <p id={`${id}-problem`} role="alert" className="text-sm text-bad-ink">
                  {problem}
                </p>
              )}
            </div>
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" variant="primary" disabled={pending}>
              {folder === undefined ? 'Create folder' : 'Rename'}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

/** The question before a folder is deleted: its boards are kept, in No folder. */
export function DeleteFolderDialog({
  folder,
  onClose,
  onDeleted,
}: {
  folder: BoardFolder;
  onClose: () => void;
  onDeleted: (folder: BoardFolder) => void;
}) {
  const remove = useDeleteFolder((deleted) => {
    onDeleted(deleted);
    onClose();
  });
  const count = folder.board_count;
  const moves = `${String(count)} ${count === 1 ? 'board moves' : 'boards move'} to No folder.`;
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Delete folder “{folder.name}”?</DialogTitle>
          <DialogDescription>
            {count === 0 ? 'The folder is empty.' : moves} The boards themselves are not deleted.
          </DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button type="button" variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button
            type="button"
            className="border-bad text-bad"
            disabled={remove.isPending}
            onClick={() => {
              remove.mutate({ folder, idempotencyKey: newIdempotencyKey() });
            }}
          >
            Delete folder
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
