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
import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { PayerChoice } from './PayerChoice';
import { aiPayerQuery } from './queries';
import {
  payerBody,
  payerProblem,
  usePayerForm,
  useRecordedAcceptance,
  useSaveAiPayer,
} from './use-ai-payer';

/**
 * Who pays for AI accounts (mockup `MODALS.payer`), opened from the Who pays card of the pool
 * section. Mount it while it is open; closing unmounts the form.
 */
export function PayerDialog({ onClose }: { onClose: () => void }) {
  const payer = useQuery(aiPayerQuery());
  const form = usePayerForm(payer.data);
  const write = useSaveAiPayer();
  const [problem, setProblem] = useState('');
  const view = payer.data;
  const recorded = useRecordedAcceptance(view);

  const submit = () => {
    if (!view) return;
    const refused = payerProblem(view, form.value, form.accepted, recorded);
    setProblem(refused ?? '');
    if (refused !== null || form.value === null) return;
    write.save(payerBody(form.value, form.accepted, recorded), onClose);
  };

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Who pays for AI accounts</DialogTitle>
          <DialogDescription>
            The choice applies to the whole instance. Admins can change it any time.
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          {view ? (
            <PayerChoice
              view={view}
              value={form.value}
              onValueChange={(next) => {
                form.pick(next);
                setProblem('');
                write.reset();
              }}
              accepted={form.accepted}
              onAcceptedChange={form.accept}
              recorded={recorded}
            />
          ) : payer.isError ? (
            <p role="alert" className="text-[12.5px] text-bad-ink">
              Could not load who pays.
            </p>
          ) : (
            <p className="text-md text-fg-3">Loading…</p>
          )}
          {write.stepUp}
          {problem || write.error ? (
            <p role="alert" className="text-[12.5px] text-bad-ink">
              {problem || write.error}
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
            disabled={!view || write.pending}
            onClick={submit}
          >
            Save choice
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
