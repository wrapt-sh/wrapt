import {
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
} from '@wrapt/ui';
import { useId, useState, type SyntheticEvent } from 'react';
import { newIdempotencyKey } from '@wrapt/api-client/query';
import { useCurrentUser } from '@/shell/sdk';
import { useNoteActions } from '../actions';
import { errorDetail } from '../errors';
import type { SpaceKind } from '../types';

const NAME_MAX = 100;

/**
 * "New teamspace" (WK2b D8; the API calls it a space): a name of 1 to 100 characters and a kind.
 * Workspace ones are offered to admins only; everyone may create a Restricted one (NTS-FR-02).
 */
export default function NewSpaceDialog({ onClose }: { onClose: () => void }) {
  const user = useCurrentUser();
  const actions = useNoteActions();
  const isAdmin = user.role === 'admin';
  const [name, setName] = useState('');
  const [kind, setKind] = useState<SpaceKind>(isAdmin ? 'workspace' : 'restricted');
  const [error, setError] = useState<string | null>(null);
  const nameId = useId();
  const trimmed = name.trim();
  const valid = trimmed.length >= 1 && trimmed.length <= NAME_MAX;
  const mutation = actions.createSpaceMutation;

  const submit = (event: SyntheticEvent) => {
    event.preventDefault();
    if (!valid) return;
    setError(null);
    mutation.mutate(
      { body: { name: trimmed, kind }, idempotencyKey: newIdempotencyKey() },
      {
        onSuccess: onClose,
        onError: (failure) => {
          setError(errorDetail(failure, 'Could not create the teamspace.'));
        },
      },
    );
  };

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <form onSubmit={submit} className="flex flex-col">
          <DialogHeader>
            <DialogTitle>New teamspace</DialogTitle>
            <DialogDescription>
              A teamspace groups pages and sets who can read and edit them.
            </DialogDescription>
          </DialogHeader>
          <div className="flex flex-col gap-3 px-5 py-3">
            <div className="flex flex-col gap-1">
              <label htmlFor={nameId} className="text-sm font-medium">
                Name
              </label>
              <Input
                id={nameId}
                value={name}
                maxLength={NAME_MAX}
                autoComplete="off"
                onChange={(event) => {
                  setName(event.target.value);
                }}
              />
            </div>
            <fieldset className="flex flex-col gap-1">
              <legend className="text-sm font-medium">Kind</legend>
              {isAdmin && (
                <label className="flex items-center gap-2 text-md">
                  <input
                    type="radio"
                    name="space-kind"
                    checked={kind === 'workspace'}
                    onChange={() => {
                      setKind('workspace');
                    }}
                  />
                  Workspace
                  <span className="text-sm text-fg-2">Everyone in the organisation can read.</span>
                </label>
              )}
              <label className="flex items-center gap-2 text-md">
                <input
                  type="radio"
                  name="space-kind"
                  checked={kind === 'restricted'}
                  onChange={() => {
                    setKind('restricted');
                  }}
                />
                Restricted
                <span className="text-sm text-fg-2">Only the people you add can read.</span>
              </label>
            </fieldset>
          </div>
          {actions.writeState.label && (
            <p className="px-5 text-sm text-fg-2">{actions.writeState.label}</p>
          )}
          {error && (
            <p role="alert" className="px-5 text-sm text-bad-ink">
              {error}
            </p>
          )}
          <DialogFooter>
            <Button type="button" onClick={onClose}>
              Cancel
            </Button>
            <Button
              type="submit"
              variant="primary"
              disabled={!valid || mutation.isPending || actions.writeState.disabled}
            >
              Create teamspace
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
