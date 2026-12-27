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
import { useQuery } from '@tanstack/react-query';
import { useId, useMemo, useRef, useState, type SyntheticEvent } from 'react';
import { useNoteActions } from '../actions';
import { spacesQuery } from '../requests';
import { attachTarget } from '../attach-target';
import { errorDetail } from '../errors';
import { isValidTitle, TITLE_MAX } from '../patch';
import { sortSpaces } from '../tree-model';
import type { CreateNote } from '../types';
import { canEdit } from './access';

/**
 * The new-page dialog of `/notes?new=1` (WK2b D5): the space (only those the caller can write
 * to), an optional title, and "Attached to <ref>" when `attach` is a valid ref. The page is
 * created with one `Idempotency-Key` and opened.
 */
export default function NewPageDialog({
  space,
  parent,
  attach,
  onClose,
}: {
  space: string | undefined;
  parent: string | undefined;
  attach: string | undefined;
  onClose: () => void;
}) {
  const spaces = useQuery(spacesQuery());
  const actions = useNoteActions();
  const writable = useMemo(
    () => sortSpaces(spaces.data?.items ?? []).filter((s) => canEdit(s.my_role)),
    [spaces.data],
  );
  const [chosen, setChosen] = useState<string | null>(null);
  const [title, setTitle] = useState('');
  const [error, setError] = useState<string | null>(null);
  const spaceId = useId();
  const titleId = useId();
  const titleRef = useRef<HTMLInputElement | null>(null);
  const target = attachTarget(attach);

  const selected = chosen ?? (writable.find((s) => s.id === space) ?? writable[0])?.id ?? '';
  const titleOk = title === '' || isValidTitle(title);

  const submit = (event: SyntheticEvent) => {
    event.preventDefault();
    if (selected === '' || !titleOk) return;
    setError(null);
    const body: CreateNote = {
      space_id: selected,
      title: title.trim() === '' ? 'Untitled' : title.trim(),
      ...(parent !== undefined && selected === space ? { parent } : {}),
      ...(target === null ? {} : { attach_to: [target] }),
    };
    actions.createPage(body, (failure) => {
      setError(errorDetail(failure, 'Could not create the page.'));
    });
  };

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent initialFocus={titleRef}>
        <form onSubmit={submit} className="flex flex-col">
          <DialogHeader>
            <DialogTitle>New page</DialogTitle>
            <DialogDescription>
              {target === null
                ? 'Create a page in a teamspace or in Private.'
                : `Attached to ${target}`}
            </DialogDescription>
          </DialogHeader>
          <div className="flex flex-col gap-3 px-5 py-3">
            <div className="flex flex-col gap-1">
              <label htmlFor={spaceId} className="text-sm font-medium">
                Place
              </label>
              <select
                id={spaceId}
                value={selected}
                disabled={writable.length === 0}
                className="h-control w-full rounded-sm border border-line-control bg-surface px-2 text-md text-fg"
                onChange={(event) => {
                  setChosen(event.target.value);
                }}
              >
                {writable.map((s) => (
                  <option key={s.id} value={s.id}>
                    {s.name}
                  </option>
                ))}
              </select>
              {spaces.isSuccess && writable.length === 0 && (
                <p className="text-sm text-fg-2">You cannot add pages to any teamspace.</p>
              )}
            </div>
            <div className="flex flex-col gap-1">
              <label htmlFor={titleId} className="text-sm font-medium">
                Title
              </label>
              <Input
                id={titleId}
                value={title}
                maxLength={TITLE_MAX}
                placeholder="Untitled"
                ref={titleRef}
                autoComplete="off"
                onChange={(event) => {
                  setTitle(event.target.value);
                }}
              />
            </div>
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
              disabled={
                selected === '' || !titleOk || actions.createPending || actions.writeState.disabled
              }
            >
              Create page
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
