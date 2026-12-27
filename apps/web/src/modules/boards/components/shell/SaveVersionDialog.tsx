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
  Input,
} from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useId, useState, type SyntheticEvent } from 'react';
import { guardedMutationFn, notify } from '@/shell/sdk';
import { invalidateBoardData } from '../../invalidation';
import { errorDetail } from '../../errors';
import { saveVersion } from '../../versions/api';
import { versionNameProblem } from '../../versions/model';

/**
 * Save version (BRD-FR-80): names the document as it is now, over
 * `POST /boards/{key}/versions`. The name has 1 to 255 characters.
 */
export function SaveVersionDialog({
  boardKey,
  onClose,
}: {
  boardKey: string;
  onClose: () => void;
}) {
  const [name, setName] = useState('');
  const [shown, setShown] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const id = useId();
  const problem = versionNameProblem(name);

  const save = useMutation({
    // The key and the name are fixed when the form is sent, so an automatic retry repeats the
    // same request.
    mutationFn: guardedMutationFn((send: { name: string; key: string }) =>
      saveVersion(boardKey, send.name, send.key),
    ),
    onSuccess: () => {
      invalidateBoardData();
      notify({ title: `Saved version “${name.trim()}”` });
      onClose();
    },
    onError: (failure: unknown) => {
      setError(errorDetail(failure, 'Could not save the version.'));
    },
  });

  const submit = (event: SyntheticEvent): void => {
    event.preventDefault();
    setShown(true);
    setError(null);
    if (problem !== undefined || save.isPending) return;
    save.mutate({ name, key: newIdempotencyKey() });
  };
  const shownProblem = shown ? problem : undefined;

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
            <DialogTitle>Save version</DialogTitle>
            <DialogDescription>
              Keeps the board as it is now, so you can come back to it later.
            </DialogDescription>
          </DialogHeader>
          <DialogBody>
            <div className="flex flex-col gap-1.5">
              <label htmlFor={`${id}-name`} className="text-sm font-medium text-fg-2">
                Name
              </label>
              <Input
                id={`${id}-name`}
                value={name}
                aria-invalid={shownProblem !== undefined}
                aria-describedby={shownProblem === undefined ? undefined : `${id}-name-problem`}
                onChange={(event) => {
                  setName(event.target.value);
                }}
              />
              {shownProblem !== undefined && (
                <p id={`${id}-name-problem`} className="text-sm text-bad-ink">
                  {shownProblem}
                </p>
              )}
            </div>
            {error !== null && (
              <p role="alert" className="text-sm text-bad-ink">
                {error}
              </p>
            )}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" disabled={save.isPending}>
              {save.isPending ? 'Saving…' : 'Save version'}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
