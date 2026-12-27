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
} from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useState } from 'react';
import { guardedMutationFn, notify } from '@/shell/sdk';
import { invalidateBoardsAfterRestore } from '../../invalidation';
import { errorDetail } from '../../errors';
import { restoreVersion, saveVersion } from '../../versions/api';
import { BEFORE_RESTORE_LABEL, restoreSummary, versionTitle } from '../../versions/model';
import type { BoardVersion, RestoreOutcome } from '../../versions/types';

/** The `Idempotency-Key` of the safety version and of the restore of one submission. */
interface RestoreKeys {
  safety: string;
  restore: string;
}

/**
 * Restore a version (BRD-FR-80, ADR-0101 §4). Restore is a forward change of the live document,
 * not an editor undo step, so it first saves a "Before restore" version through the ordinary
 * save-version endpoint (restoring that one goes back), and only then calls `:restore`. If the
 * safety version cannot be saved (for example the board already holds 100), nothing is restored.
 * The board stays connected: the change arrives through the collaboration socket.
 */
export function RestoreDialog({
  boardKey,
  version,
  onClose,
}: {
  boardKey: string;
  version: BoardVersion;
  onClose: () => void;
}) {
  const [error, setError] = useState<string | null>(null);
  const title = versionTitle(version);

  // The keys are made once per click and travel as the mutation variables, so an automatic retry
  // of a request whose response was lost repeats the same two requests, not two new ones.
  const restore = useMutation({
    mutationFn: guardedMutationFn<RestoreKeys, RestoreOutcome>(async (keys) => {
      await saveVersion(boardKey, BEFORE_RESTORE_LABEL, keys.safety);
      return restoreVersion(boardKey, version.id, keys.restore);
    }),
    onSuccess: (outcome) => {
      invalidateBoardsAfterRestore();
      notify({ title: 'Version restored', description: restoreSummary(title, outcome) });
      onClose();
    },
    onError: (failure: unknown) => {
      // The safety version may have been saved before the restore failed, so the list is stale.
      invalidateBoardsAfterRestore();
      setError(errorDetail(failure, 'Could not restore the version.'));
    },
  });

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Restore “{title}”?</DialogTitle>
          <DialogDescription>
            Restore applies as a change; everyone stays connected. A “{BEFORE_RESTORE_LABEL}”
            version is saved first; restore that version to go back.
          </DialogDescription>
        </DialogHeader>
        {error !== null && (
          <DialogBody>
            <p role="alert" className="text-sm text-bad-ink">
              {error}
            </p>
          </DialogBody>
        )}
        <DialogFooter>
          <Button variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button
            disabled={restore.isPending}
            onClick={() => {
              setError(null);
              restore.mutate({ safety: newIdempotencyKey(), restore: newIdempotencyKey() });
            }}
          >
            {restore.isPending ? 'Restoring…' : 'Restore'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
