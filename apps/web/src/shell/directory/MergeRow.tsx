import { Button } from '@wrapt/ui';
import { PersonName } from '../people/sdk';
import type { DirectoryMerge } from './directory-api';

/** What people call a record in a sentence; the CRM says "company", the Directory "organization". */
export type ContactKind = 'person' | 'company' | 'organization';

/** `2 Oct 2026`, for a time or a calendar date. */
export const day = (iso: string): string =>
  new Date(iso).toLocaleDateString('en-GB', {
    day: 'numeric',
    month: 'short',
    year: 'numeric',
    timeZone: 'UTC',
  });

/** A merge can be undone while its `undo_until` is in the future; only an administrator gets one. */
export const undoable = (merge: DirectoryMerge, now = Date.now()): boolean =>
  merge.undo_until != null && new Date(merge.undo_until).getTime() > now;

/** The mockup's `.linkrow`. */
export const LINKROW =
  'flex items-start gap-2 rounded-[7px] border border-line px-2.5 py-[7px] text-[12.5px]';

/** One merge into the record, with the undo button while there is one. */
export function MergeRow({
  merge,
  kind,
  undoLabel,
  onUndo,
}: {
  merge: DirectoryMerge;
  kind: ContactKind;
  undoLabel: string;
  onUndo: () => void;
}) {
  const canUndo = undoable(merge);
  return (
    <>
      <span className="min-w-0 flex-1">
        <span className="font-mono">{merge.from.ref}</span> {merge.from.name ?? ''} was merged into
        this {kind} on {day(merge.at)} by <PersonName userId={merge.by} />
        {canUndo ? (
          <>
            <br />
            <span className="text-sm text-fg-3">
              Undo possible until {day(merge.undo_until ?? merge.at)}
            </span>
          </>
        ) : null}
      </span>
      {canUndo ? (
        <Button size="sm" onClick={onUndo}>
          {undoLabel}
        </Button>
      ) : null}
    </>
  );
}
