import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { Dsec } from '../parts/Dsec';
import { PersonName } from '../people/sdk';
import { useCurrentUser } from '../user-hook';
import { directoryPeekQuery, type DirectoryMerge } from './directory-api';
import { UndoMergeDialog } from './UndoMergeDialog';

const day = (iso: string): string =>
  new Date(iso).toLocaleDateString('en-GB', {
    day: 'numeric',
    month: 'short',
    year: 'numeric',
    timeZone: 'UTC',
  });

/** A merge can be undone while its `undo_until` is in the future. */
const undoable = (merge: DirectoryMerge, now = Date.now()): boolean =>
  merge.undo_until != null && new Date(merge.undo_until).getTime() > now;

/**
 * The "Merges" section of a company or a person (the mockup's CRM drawer): which records were
 * merged into this one and "Undo merge" while the window is open. Admins only, and only when there
 * is something to undo; a failed read draws nothing.
 */
export function DirectoryMerges({
  refId,
  kind,
  onChanged,
}: {
  refId: string;
  kind: 'person' | 'company';
  /** Refreshes what the caller shows of the two contacts after an undo. */
  onChanged?: (refs: readonly string[]) => Promise<void>;
}) {
  const user = useCurrentUser();
  const admin = user.role === 'admin';
  const peek = useQuery({ ...directoryPeekQuery(refId), enabled: admin });
  const [open, setOpen] = useState<DirectoryMerge>();
  const rows = (peek.data?.merges ?? []).filter((m) => undoable(m));
  const showRows = admin && !peek.isError && rows.length > 0;
  return (
    <>
      {showRows ? (
        <Dsec title="Merges">
          {rows.map((m) => (
            <div
              key={m.merge_id}
              className="flex items-start gap-2 rounded-[7px] border border-line px-2.5 py-[7px] text-[12.5px]"
            >
              <span className="min-w-0 flex-1">
                <span className="font-mono">{m.from.ref}</span> {m.from.name ?? ''} was merged into
                this {kind} on {day(m.at)} by <PersonName userId={m.by} />
                <br />
                <span className="text-sm text-fg-3">
                  Undo possible until {day(m.undo_until ?? m.at)}
                </span>
              </span>
              <Button
                size="sm"
                onClick={() => {
                  setOpen(m);
                }}
              >
                Undo merge
              </Button>
            </div>
          ))}
        </Dsec>
      ) : null}
      {open ? (
        <UndoMergeDialog
          into={refId}
          kind={kind}
          merge={open}
          {...(onChanged === undefined ? {} : { onChanged })}
          onClose={() => {
            setOpen(undefined);
          }}
        />
      ) : null}
    </>
  );
}
