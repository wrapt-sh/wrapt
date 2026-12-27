import { newIdempotencyKey } from '@wrapt/api-client/query';
import {
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useState } from 'react';
import { EntityLink, guardedMutationFn } from '@/shell/sdk';
import { invalidateNotes } from '../invalidation';
import { attachNote } from '../requests';
import { errorDetail } from '../errors';
import type { Note } from '../types';
import AttachPicker from './AttachPicker';

/**
 * "Attach a page to T-1" (`/notes?attach=T-1`, WK2b D13): searches pages, sends
 * `POST /notes/{page}:attach {target}` for the chosen one, confirms and links to the entity.
 */
export default function AttachPageDialog({
  target,
  onClose,
}: {
  target: string;
  onClose: () => void;
}) {
  const [done, setDone] = useState<string | null>(null);
  const attach = useMutation<Note, Error, { page: string; idempotencyKey: string }>({
    mutationFn: guardedMutationFn((vars: { page: string; idempotencyKey: string }) =>
      attachNote(vars.page, target, vars.idempotencyKey),
    ),
    onSuccess: (_note, vars) => {
      setDone(vars.page);
      // The page, its lists and the target's incoming links.
      void invalidateNotes([vars.page, target]);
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
          <DialogTitle>Attach a page to {target}</DialogTitle>
          <DialogDescription>Search for a page; it will be attached to {target}.</DialogDescription>
        </DialogHeader>
        <div className="flex flex-col gap-3 px-5">
          {done === null ? (
            <AttachPicker
              exclude={[]}
              kind="note"
              placeholder="Search pages…"
              onPick={(page) => {
                attach.mutate({ page, idempotencyKey: newIdempotencyKey() });
              }}
              onClose={onClose}
            />
          ) : (
            <p role="status" className="text-md">
              Attached {done} to {target}.{' '}
              <EntityLink refId={target} aria-label={`Open ${target}`}>
                Open {target}
              </EntityLink>
            </p>
          )}
          {attach.isError && done === null ? (
            <p role="alert" className="text-sm text-bad-ink">
              {errorDetail(attach.error, 'Could not attach the page.')}
            </p>
          ) : null}
        </div>
        <DialogFooter>
          <Button type="button" onClick={onClose}>
            {done === null ? 'Cancel' : 'Done'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
