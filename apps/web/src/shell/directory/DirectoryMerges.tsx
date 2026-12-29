import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { Dsec } from '../parts/Dsec';
import { useCurrentUser } from '../user-hook';
import { directoryPeekQuery, type DirectoryMerge } from './directory-api';
import { LINKROW, MergeRow, undoable } from './MergeRow';
import { UndoMergeDialog } from './UndoMergeDialog';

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
            <div key={m.merge_id} className={LINKROW}>
              <MergeRow
                merge={m}
                kind={kind}
                undoLabel="Undo merge"
                onUndo={() => {
                  setOpen(m);
                }}
              />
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
