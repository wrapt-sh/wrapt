import { newIdempotencyKey } from '@wrapt/api-client/query';
import {
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  Menu,
  MenuContent,
  MenuItem,
  MenuSeparator,
  MenuTrigger,
} from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { MoreHorizontal } from 'lucide-react';
import { useState } from 'react';
import { guardedMutationFn, notify } from '@/shell/sdk';
import { invalidateBoardData, invalidateBoardTemplates } from '../../invalidation';
import { ShortcutsDialog } from '../../shortcuts/ShortcutsDialog';
import { errorDetail } from '../../errors';
import { boardLifecycle, duplicateBoard, trashBoard } from '../../requests';
import type { BoardRecord } from '../../types';
import { canMove, MoveToFolderDialog } from '../list/MoveToFolder';
import { SaveAsTemplateDialog } from './SaveAsTemplateDialog';

/**
 * The board menu (mockup `bd-board-menu`): Export as PNG, Duplicate, Version history, Save as
 * template, Archive and Delete. Save as template, Archive and Delete are the owner's (and
 * admins', who have the owner role on every board); Export, Duplicate and Version history go to
 * anyone who can open the board. `onVersions` opens the versions panel (group E supplies it).
 */
export function BoardMenu({
  board,
  onExport,
  onVersions,
  onComments,
}: {
  board: BoardRecord;
  onExport: () => void;
  onVersions?: () => void;
  /** Opens the board's comment threads (not given to viewers, who have comments off). */
  onComments?: () => void;
}) {
  const navigate = useNavigate();
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [templateOpen, setTemplateOpen] = useState(false);
  const [moveOpen, setMoveOpen] = useState(false);
  const [shortcutsOpen, setShortcutsOpen] = useState(false);
  const owner = board.my_role === 'owner';
  const refresh = (): void => {
    invalidateBoardData();
  };
  // Archive and delete can remove a template board, so the template pickers refresh too.
  const refreshTemplates = (): void => {
    refresh();
    invalidateBoardTemplates();
  };
  const fail = (title: string) => (error: unknown) => {
    notify({ title, description: errorDetail(error, 'Try again.') });
  };

  const duplicate = useMutation({
    mutationFn: guardedMutationFn(() => duplicateBoard(board.key, {}, newIdempotencyKey())),
    onSuccess: (copy: BoardRecord) => {
      refresh();
      notify({ title: `Duplicated as “${copy.title}”` });
      void navigate({ to: '/boards/$key', params: { key: copy.key } });
    },
    onError: fail('Could not duplicate the board'),
  });
  const archive = useMutation({
    mutationFn: guardedMutationFn(() => boardLifecycle('archive', board.key, newIdempotencyKey())),
    onSuccess: () => {
      refreshTemplates();
      notify({ title: `Archived “${board.title}”` });
      void navigate({ to: '/boards' });
    },
    onError: fail('Could not archive the board'),
  });
  const trash = useMutation({
    mutationFn: guardedMutationFn(() => trashBoard(board.key, newIdempotencyKey())),
    onSuccess: () => {
      refreshTemplates();
      notify({
        title: `Moved “${board.title}” to the trash`,
        description: 'It stays there for 30 days.',
      });
      void navigate({ to: '/boards' });
    },
    onError: fail('Could not delete the board'),
  });

  return (
    <>
      <Menu>
        <MenuTrigger
          render={
            <Button
              variant="ghost"
              size="icon-sm"
              className="size-6 min-w-0 text-fg-3"
              aria-label="Board menu"
              title="Export, duplicate, archive"
            />
          }
        >
          <Icon icon={MoreHorizontal} size={14} />
        </MenuTrigger>
        <MenuContent align="end">
          <MenuItem onClick={onExport}>Export…</MenuItem>
          <MenuItem
            disabled={duplicate.isPending}
            onClick={() => {
              duplicate.mutate(undefined);
            }}
          >
            Duplicate board
          </MenuItem>
          {canMove(board) && (
            <MenuItem
              onClick={() => {
                setMoveOpen(true);
              }}
            >
              Move to folder…
            </MenuItem>
          )}
          {onComments && <MenuItem onClick={onComments}>Comments</MenuItem>}
          {onVersions && <MenuItem onClick={onVersions}>Version history</MenuItem>}
          <MenuItem
            onClick={() => {
              setShortcutsOpen(true);
            }}
          >
            Keyboard shortcuts…
          </MenuItem>
          {owner && (
            <>
              <MenuItem
                onClick={() => {
                  setTemplateOpen(true);
                }}
              >
                Save as template…
              </MenuItem>
              <MenuSeparator />
              <MenuItem
                disabled={archive.isPending}
                onClick={() => {
                  archive.mutate(undefined);
                }}
              >
                Archive board
              </MenuItem>
              <MenuItem
                className="text-bad"
                onClick={() => {
                  setConfirmDelete(true);
                }}
              >
                Delete board…
              </MenuItem>
            </>
          )}
        </MenuContent>
      </Menu>
      {shortcutsOpen && (
        <ShortcutsDialog
          onClose={() => {
            setShortcutsOpen(false);
          }}
        />
      )}
      {moveOpen && (
        <MoveToFolderDialog
          board={board}
          onClose={() => {
            setMoveOpen(false);
          }}
        />
      )}
      {templateOpen && (
        <SaveAsTemplateDialog
          board={board}
          onClose={() => {
            setTemplateOpen(false);
          }}
        />
      )}
      {confirmDelete && (
        <Dialog
          open
          onOpenChange={(next) => {
            if (!next) setConfirmDelete(false);
          }}
        >
          <DialogContent>
            <DialogHeader>
              <DialogTitle>Delete “{board.title}”?</DialogTitle>
              <DialogDescription>
                The board moves to the trash and can be restored for 30 days.
              </DialogDescription>
            </DialogHeader>
            <DialogFooter>
              <Button
                variant="ghost"
                onClick={() => {
                  setConfirmDelete(false);
                }}
              >
                Cancel
              </Button>
              <Button
                className="border-bad text-bad"
                disabled={trash.isPending}
                onClick={() => {
                  trash.mutate(undefined);
                }}
              >
                Move to trash
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
    </>
  );
}
