import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
} from '@wrapt/ui';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { useId, useState, type SubmitEvent } from 'react';
import { guardedMutationFn } from '@/data/write-guard';
import { useStepUp } from '@/shell/auth/StepUp';
import { AuthError, AuthField } from '@/shell/onboarding/public/AuthCard';
import { PasswordField } from '@/shell/onboarding/public/PasswordField';
import { useShellServices } from '@/shell/services';
import { setupInstanceQuery } from '@/shell/setup/queries';
import { passwordStatusQuery, signInMethodsQuery } from '@/shell/settings/account/queries';
import { WriteGate } from '@/shell/states/WriteGate';
import { writeErrorMessage } from '@/shell/states/write-error';
import {
  accountFieldErrors,
  createAccount,
  isEmailUnavailable,
  reloadSession,
  type AccountCreate,
  type AccountFieldErrors,
} from './api';

/**
 * Create your account (mockup `MODALS['create-account']`, OV1b plan D8): the local owner has no
 * account, so this asks for a name, an address and a password, and ends local mode. On `204` the
 * session is new (the CSRF token changed): bootstrap is read again, then `onCreated` runs, and a
 * caller that was refused with `account_required` repeats its action there.
 *
 * `step_up_required` shows the shared prompt (a `local` session confirms with one click on the
 * server's page). `422` shows a message under the field it names; `409 conflict` with an `/email`
 * field error `email_unavailable` says the address is taken. Nothing typed is stored or cached: the mutation is dropped as it settles.
 *
 * The session is read again even when the dialog is dismissed before the answer arrives: that work
 * is the mutation's own `onSuccess`, not the dialog's, so it survives `reset()` and unmounting.
 */
export function CreateAccountDialog({
  open,
  onOpenChange,
  onCreated,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Runs after the account exists and the new session's token is in place. */
  onCreated?: () => void;
}) {
  const { api } = useShellServices();
  const queryClient = useQueryClient();
  const stepUp = useStepUp();
  const ids = useId();
  const [name, setName] = useState('');
  const [email, setEmail] = useState('');
  const [password, setPassword] = useState('');
  const [field, setField] = useState<AccountFieldErrors>({});
  const [other, setOther] = useState<string>();

  const create = useMutation({
    gcTime: 0,
    mutationFn: guardedMutationFn((body: AccountCreate) => createAccount(api, body)),
    // Mutation-level, so it still runs when the dialog is dismissed before the answer: the server
    // has replaced the session cookie, and the old CSRF token would refuse every later write.
    onSuccess: async () => {
      await reloadSession(api);
      void queryClient.invalidateQueries({ queryKey: setupInstanceQuery(api).queryKey });
      void queryClient.invalidateQueries({ queryKey: passwordStatusQuery(api).queryKey });
      void queryClient.invalidateQueries({ queryKey: signInMethodsQuery(api).queryKey });
    },
  });

  const close = () => {
    setName('');
    setEmail('');
    setPassword('');
    setField({});
    setOther(undefined);
    create.reset();
    stepUp.dismiss();
    onOpenChange(false);
  };

  const submit = (event: SubmitEvent) => {
    event.preventDefault();
    if (create.isPending) return;
    setField({});
    setOther(undefined);
    stepUp.dismiss();
    const displayName = name.trim();
    create.mutate(
      {
        email: email.trim(),
        ...(displayName === '' ? {} : { display_name: displayName }),
        password,
      },
      {
        onSuccess: () => {
          close();
          onCreated?.();
        },
        onError: (error) => {
          if (stepUp.handle(error)) return;
          if (isEmailUnavailable(error)) {
            setField({ email: 'That address is already in use. Use another one.' });
            return;
          }
          const errors = accountFieldErrors(error);
          if (Object.keys(errors).length > 0) setField(errors);
          else setOther(writeErrorMessage(error, 'create the account'));
        },
      },
    );
  };

  const busy = create.isPending;
  const ready = email.trim() !== '' && password !== '';

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) close();
      }}
    >
      <DialogContent>
        <form noValidate onSubmit={submit}>
          <DialogHeader>
            <DialogTitle>Create your account</DialogTitle>
            <DialogDescription>
              Add people or move Wrapt to a server: first create your account. You will sign in with
              it from then on.
            </DialogDescription>
          </DialogHeader>
          <DialogBody>
            <AuthField id={`${ids}-name`} label="Your name">
              <Input
                id={`${ids}-name`}
                type="text"
                autoComplete="name"
                maxLength={100}
                value={name}
                disabled={busy}
                {...(field.name === undefined
                  ? {}
                  : { 'aria-invalid': true, 'aria-describedby': `${ids}-name-error` })}
                onChange={(event) => {
                  setName(event.target.value);
                }}
              />
              {field.name !== undefined && (
                <span id={`${ids}-name-error`} role="alert" className="text-sm text-bad-ink">
                  {field.name}
                </span>
              )}
            </AuthField>
            <AuthField id={`${ids}-email`} label="Email">
              <Input
                id={`${ids}-email`}
                type="email"
                autoComplete="username"
                value={email}
                disabled={busy}
                {...(field.email === undefined
                  ? {}
                  : { 'aria-invalid': true, 'aria-describedby': `${ids}-email-error` })}
                onChange={(event) => {
                  setEmail(event.target.value);
                }}
              />
              {field.email !== undefined && (
                <span id={`${ids}-email-error`} role="alert" className="text-sm text-bad-ink">
                  {field.email}
                </span>
              )}
            </AuthField>
            <PasswordField
              id={`${ids}-password`}
              label="Password"
              value={password}
              onChange={setPassword}
              disabled={busy}
              {...(field.password === undefined ? {} : { error: field.password })}
            />
            {stepUp.prompt}
            {other === undefined ? null : <AuthError>{other}</AuthError>}
          </DialogBody>
          <DialogFooter>
            <Button type="button" onClick={close}>
              Cancel
            </Button>
            <WriteGate>
              {(disabled) => (
                <Button type="submit" variant="primary" disabled={disabled || busy || !ready}>
                  Create account
                </Button>
              )}
            </WriteGate>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
