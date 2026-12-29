import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@wrapt/ui';
import { Info } from 'lucide-react';
import { useRef, useState, type ReactNode } from 'react';
import { newIdempotencyKey } from '@wrapt/api-client/query';
import { notify } from '@/data/notify';
import { useUndoMerge, type DirectoryMerge } from './directory-api';
import type { ContactKind } from './MergeRow';
import { undoRefusal } from './undo-reasons';

/** "Plugin A, Plugin B was purged": the names joined, with the verb that agrees. */
function purgedLine(names: string[]): string {
  const verb = names.length === 1 ? 'was' : 'were';
  return `${names.join(', ')} ${verb} purged since the merge, so there is nothing to restore there.`;
}

/** The mockup's `.conn-note`: a shaded block with an info icon. */
function Note({ children }: { children: ReactNode }) {
  return (
    <div role="note" className="flex items-start gap-2 rounded-lg bg-sunken px-3 py-2 text-sm">
      <Info aria-hidden size={14} className="mt-px shrink-0 text-fg-3" />
      <span>{children}</span>
    </div>
  );
}

/**
 * Undo a merge (the mockup's `dirundo`): the record that went comes back with the facts it had.
 * Stays open with the reason in words when the server refuses.
 */
export function UndoMergeDialog({
  into,
  kind,
  merge,
  onChanged,
  onClose,
}: {
  /** The record the merge went into. */
  into: string;
  kind: ContactKind;
  merge: DirectoryMerge;
  onChanged?: (refs: readonly string[]) => Promise<void>;
  onClose: () => void;
}) {
  const [problem, setProblem] = useState<string>();
  const undo = useUndoMerge(into, merge.from.ref, onChanged);
  // One key for this dialog: a retry of the same undo replays instead of repeating it.
  const requestKey = useRef(newIdempotencyKey());
  const purged = merge.nothing_to_restore.map((p) => p.name);
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Undo this merge?</DialogTitle>
        </DialogHeader>
        <DialogBody>
          <Note>
            <span className="font-mono">{merge.from.ref}</span> comes back with the facts it had
            before the merge. Plugins move their own data back. Changes made to the merged {kind}{' '}
            since then stay with it.
          </Note>
          {purged.length > 0 ? <Note>{purgedLine(purged)}</Note> : null}
          {problem ? (
            <p role="alert" className="text-sm text-bad-ink">
              {problem}
            </p>
          ) : null}
        </DialogBody>
        <DialogFooter>
          <Button type="button" onClick={onClose}>
            Cancel
          </Button>
          <Button
            type="button"
            variant="primary"
            disabled={undo.isPending}
            onClick={() => {
              setProblem(undefined);
              undo.mutate(
                { mergeId: merge.merge_id, key: requestKey.current },
                {
                  onSuccess: (done) => {
                    const kept = done.kept.length;
                    const stayed =
                      kept === 0
                        ? ''
                        : kept === 1
                          ? ' 1 row stayed as it is now.'
                          : ` ${String(kept)} rows stayed as they are now.`;
                    onClose();
                    notify({
                      title: `Merge undone. ${done.from_ref} is back with the facts it had.${stayed}`,
                    });
                  },
                  onError: (error) => {
                    setProblem(undoRefusal(error));
                  },
                },
              );
            }}
          >
            Undo merge
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
