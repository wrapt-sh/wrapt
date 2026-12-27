import { newIdempotencyKey } from '@wrapt/api-client/query';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
} from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { Info } from 'lucide-react';
import { invalidateQueries } from '@/data/bound-queries';
import { notify } from '@/data/notify';
import { guardedMutationFn } from '@/data/write-guard';
import { isStepUpRequired, useStepUp } from '@/shell/auth/StepUp';
import { useShellServices } from '@/shell/services';
import { WriteGate } from '@/shell/states/WriteGate';
import { writeErrorMessage } from '@/shell/states/write-error';
import { disconnect, problemReason, type CatalogEntry, type Connection } from './api';
import { reasonMessage } from './format';
import { connectionsQuery } from './queries';

/** "Disconnect <Provider>?" with the one-line warning for a connection the environment declares. */
export function DisconnectDialog({
  entry,
  connection,
  onClose,
}: {
  entry: CatalogEntry;
  connection: Connection;
  onClose: () => void;
}) {
  const { api } = useShellServices();
  const stepUp = useStepUp();
  const run = useMutation<Connection, Error, string>({
    mutationFn: guardedMutationFn((key: string) => disconnect(api, connection.id, key)),
    retry: false,
    onSuccess: () => {
      void invalidateQueries({ queryKey: connectionsQuery(api).queryKey });
      notify({ title: `${entry.name} disconnected` });
      onClose();
    },
    onError: (error) => {
      stepUp.handle(error);
    },
  });
  const close = () => {
    stepUp.dismiss();
    onClose();
  };
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) close();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{`Disconnect ${entry.name}?`}</DialogTitle>
        </DialogHeader>
        {(connection.configured_by_environment || stepUp.required || run.isError) && (
          <DialogBody>
            {connection.configured_by_environment && (
              <div className="flex items-start gap-2 rounded-md bg-[color-mix(in_oklab,var(--warn)_14%,var(--surface))] px-3 py-2 text-[12.5px] text-warn-ink">
                <Icon icon={Info} size={14} className="mt-px flex-none" />
                <span>
                  Configured by environment: the server connects it again at its next start.
                </span>
              </div>
            )}
            {stepUp.prompt}
            {run.isError && !isStepUpRequired(run.error) && (
              <p role="alert" className="text-md text-bad-ink">
                {reasonMessage(
                  problemReason(run.error),
                  entry.name,
                  writeErrorMessage(run.error, 'disconnect'),
                )}
              </p>
            )}
          </DialogBody>
        )}
        <DialogFooter>
          <Button onClick={close}>Cancel</Button>
          <WriteGate>
            {(disabled) => (
              <Button
                variant="primary"
                disabled={disabled || run.isPending}
                onClick={() => {
                  run.mutate(newIdempotencyKey());
                }}
              >
                Disconnect
              </Button>
            )}
          </WriteGate>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
