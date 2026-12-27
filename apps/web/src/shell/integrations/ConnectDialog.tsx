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
  Input,
} from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { Lock } from 'lucide-react';
import { useId, useMemo, useState } from 'react';
import { invalidateQueries } from '@/data/bound-queries';
import { notify } from '@/data/notify';
import { guardedMutationFn } from '@/data/write-guard';
import { isStepUpRequired, useStepUp } from '@/shell/auth/StepUp';
import { useShellServices } from '@/shell/services';
import { WriteGate } from '@/shell/states/WriteGate';
import { writeErrorMessage } from '@/shell/states/write-error';
import {
  connect,
  problemReason,
  reconnect,
  type CatalogEntry,
  type Connection,
  type WriteResult,
} from './api';
import {
  connectBody,
  fieldsFor,
  initialValues,
  reconnectBody,
  validate,
  type FieldError,
  type Mode,
  type ScopeKind,
} from './form';
import { reasonMessage } from './format';
import { assignLocation, type Redirect } from './location';
import { connectionsQuery } from './queries';

/**
 * Connect or Reconnect from the descriptor (plan D4): one field per config member, then one
 * write-only field per secret. A revoked card's Connect starts from that connection's settings.
 */
export function ConnectDialog({
  entry,
  connection,
  mode,
  scope,
  onClose,
  redirect = assignLocation,
}: {
  entry: CatalogEntry;
  connection?: Connection | undefined;
  mode: Mode;
  scope: ScopeKind;
  onClose: () => void;
  redirect?: Redirect;
}) {
  const { api } = useShellServices();
  const ids = useId();
  const stepUp = useStepUp();
  const fields = useMemo(() => fieldsFor(entry, scope), [entry, scope]);
  const [values, setValues] = useState(() => initialValues(fields, connection));
  const [invalid, setInvalid] = useState<FieldError | null>(null);
  const reconnecting = mode === 'reconnect' && connection !== undefined;

  const write = useMutation<WriteResult, Error, string>({
    mutationFn: guardedMutationFn((key: string) =>
      reconnecting
        ? reconnect(api, connection.id, reconnectBody(fields, values, connection), key)
        : connect(api, connectBody(entry, scope, fields, values), key),
    ),
    retry: false,
    onSuccess: (result) => {
      if (result.kind === 'oauth') {
        redirect(result.start.authorize_url);
        return;
      }
      void invalidateQueries({ queryKey: connectionsQuery(api).queryKey });
      notify({ title: `${entry.name} ${reconnecting ? 'reconnected' : 'connected'}` });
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
  const submit = () => {
    const error = validate(fields, values, mode, connection);
    setInvalid(error);
    if (error) {
      document.getElementById(`${ids}-${error.key}`)?.focus();
      return;
    }
    write.mutate(newIdempotencyKey());
  };
  const serverMessage =
    write.isError && !isStepUpRequired(write.error)
      ? reasonMessage(
          problemReason(write.error),
          entry.name,
          writeErrorMessage(write.error, reconnecting ? 'reconnect' : 'connect'),
        )
      : null;
  const message = invalid?.message ?? serverMessage;
  const verb = reconnecting ? 'Reconnect' : 'Connect';

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) close();
      }}
    >
      <DialogContent>
        <form
          noValidate
          onSubmit={(event) => {
            event.preventDefault();
            submit();
          }}
        >
          <DialogHeader>
            <DialogTitle>{`${verb} ${entry.name}`}</DialogTitle>
          </DialogHeader>
          <DialogBody>
            {fields.map((f) => {
              const id = `${ids}-${f.key}`;
              const optional = !f.required && !(f.kind === 'secret' && reconnecting);
              return (
                <div key={f.key} className="flex flex-col gap-1.25">
                  <label htmlFor={id} className="text-sm font-medium text-fg-2">
                    {f.label}
                    {optional && <span className="font-normal text-fg-3"> (optional)</span>}
                  </label>
                  <Input
                    id={id}
                    className="font-mono"
                    type={f.kind === 'secret' ? 'password' : 'text'}
                    autoComplete="off"
                    {...(f.numeric ? { inputMode: 'numeric' as const } : {})}
                    value={values[f.key] ?? ''}
                    placeholder={
                      f.kind === 'secret' ? (reconnecting ? 'Unchanged' : '') : f.placeholder
                    }
                    aria-invalid={invalid?.key === f.key ? true : undefined}
                    onChange={(event) => {
                      setValues((v) => ({ ...v, [f.key]: event.target.value }));
                    }}
                  />
                  {f.kind === 'secret' && (
                    <span className="flex items-center gap-1.5 text-sm text-fg-3">
                      <Icon icon={Lock} size={14} />
                      Write-only
                    </span>
                  )}
                </div>
              );
            })}
            {stepUp.prompt}
            {message && (
              <p role="alert" className="text-[12.5px] text-bad-ink">
                {message}
              </p>
            )}
          </DialogBody>
          <DialogFooter>
            <Button type="button" onClick={close}>
              Cancel
            </Button>
            <WriteGate>
              {(disabled) => (
                <Button type="submit" variant="primary" disabled={disabled || write.isPending}>
                  {verb}
                </Button>
              )}
            </WriteGate>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
