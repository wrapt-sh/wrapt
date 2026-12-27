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
import { EntityChip } from '@/shell/sdk';
import { confidenceText, patchRows, rowConfidence, valueText, type Shown } from '../review-model';

/**
 * Accept all like this (`⇧A`, D8): names every change the key would accept (field, target, new
 * value, confidence) and waits for the person to confirm.
 */
export default function BulkAcceptDialog({
  items,
  titles,
  busy,
  onConfirm,
  onClose,
}: {
  items: readonly Shown[];
  titles: ReadonlyMap<string, string>;
  busy: boolean;
  onConfirm: () => void;
  onClose: () => void;
}) {
  const count = items.length;
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Accept these changes?</DialogTitle>
          <DialogDescription>
            Each one is the same field, at or above the loop’s confidence threshold. They are
            written as proposed.
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          <ul className="flex flex-col gap-2 text-md">
            {items.map(({ proposal }) => {
              const row = patchRows(proposal)[0];
              const target = proposal.target_ref;
              return (
                <li key={proposal.key} className="flex flex-wrap items-center gap-1.5">
                  <span className="font-medium">{row?.label}</span>
                  {target ? (
                    <>
                      <span className="text-fg-3">on</span>
                      <EntityChip refId={target} title={titles.get(target)} />
                    </>
                  ) : null}
                  <span className="text-fg-3">to</span>
                  <b className="font-medium">{valueText(row?.after)}</b>
                  {row ? (
                    <span className="text-fg-3">
                      ({confidenceText(rowConfidence(row, proposal))})
                    </span>
                  ) : null}
                </li>
              );
            })}
          </ul>
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="primary" disabled={busy} onClick={onConfirm}>
            {`Accept ${String(count)} ${count === 1 ? 'change' : 'changes'}`}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
