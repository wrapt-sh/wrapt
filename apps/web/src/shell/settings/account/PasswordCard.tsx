import { Button, Input } from '@wrapt/ui';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useId, useState, type SubmitEvent } from 'react';
import { guardedMutationFn } from '@/data/write-guard';
import { useAccountRequired } from '@/shell/account/use-account-required';
import { useStepUp } from '@/shell/auth/StepUp';
import { AuthError, AuthField } from '@/shell/onboarding/public/AuthCard';
import { PasswordField } from '@/shell/onboarding/public/PasswordField';
import { passwordProblemMessage } from '@/shell/onboarding/public/strength';
import { useShellServices } from '@/shell/services';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { WriteGate } from '@/shell/states/WriteGate';
import { writeErrorMessage } from '@/shell/states/write-error';
import { formatDate } from '../format';
import { sessionsQuery } from '../queries';
import { AccountCard } from './AccountCard';
import { changePassword, passwordFieldErrors, type PasswordFieldErrors } from './api';
import { passwordStatusQuery, signInMethodsQuery } from './queries';

/**
 * Settings > My account, Password (ADR-0120 section 3, plan D3). The current password is asked
 * only when one is set; without one this is "Set a password". The server answers `422` with
 * `/new_password` policy codes and `/current_password` `incorrect`; `step_up_required` shows the
 * shared prompt and the person repeats the change. Nothing typed is stored or cached: the
 * mutation is dropped as it settles and the fields clear on success. `409 account_required` (the
 * local owner has no account yet, OV1b plan D8) opens the create-account dialog; the form is not
 * repeated, because the account is created with its own password.
 */
export function PasswordCard() {
  const { api } = useShellServices();
  const queryClient = useQueryClient();
  const query = useQuery(passwordStatusQuery(api));
  const stepUp = useStepUp();
  const accountRequired = useAccountRequired();
  const ids = useId();
  const [current, setCurrent] = useState('');
  const [next, setNext] = useState('');
  const [field, setField] = useState<PasswordFieldErrors>({});
  const [other, setOther] = useState<string>();
  const [changedOn, setChangedOn] = useState<string>();

  const change = useMutation({
    gcTime: 0,
    mutationFn: guardedMutationFn((v: { current: string; next: string }) =>
      changePassword(api, {
        ...(v.current === '' ? {} : { current_password: v.current }),
        new_password: v.next,
      }),
    ),
  });

  const isSet = query.data?.set ?? false;

  const submit = (event: SubmitEvent) => {
    event.preventDefault();
    if (change.isPending) return;
    setField({});
    setOther(undefined);
    setChangedOn(undefined);
    stepUp.dismiss();
    change.mutate(
      { current: isSet ? current : '', next },
      {
        onSuccess: () => {
          const now = new Date().toISOString();
          setCurrent('');
          setNext('');
          setChangedOn(formatDate(now));
          queryClient.setQueryData(passwordStatusQuery(api).queryKey, {
            set: true,
            changed_at: now,
          });
          void queryClient.invalidateQueries({ queryKey: signInMethodsQuery(api).queryKey });
          // A change signs the other sessions out.
          void queryClient.invalidateQueries({ queryKey: sessionsQuery(api).queryKey });
        },
        onError: (error) => {
          // No retry: the account is created with its own password.
          if (accountRequired.handle(error)) return;
          if (stepUp.handle(error)) return;
          const errors = passwordFieldErrors(error);
          if (errors.newPassword !== undefined || errors.currentIncorrect === true)
            setField(errors);
          else setOther(writeErrorMessage(error, 'change the password'));
        },
      },
    );
  };

  const title = isSet || !query.data ? 'Password' : 'Set a password';
  const hint = !query.data
    ? undefined
    : isSet
      ? 'Change the password you sign in with'
      : 'You sign in with a provider now. A password gives you another way in.';
  const ready = next !== '' && (!isSet || current !== '');

  return (
    <AccountCard title={title} hint={hint}>
      {query.isPending && <LoadingState label="Loading your password settings" />}
      {query.isError && (
        <ErrorState
          title="Couldn't load your password settings"
          onRetry={() => {
            void query.refetch();
          }}
        />
      )}
      {query.data && (
        <form noValidate onSubmit={submit} className="flex max-w-md flex-col gap-3.5">
          {changedOn === undefined ? null : (
            <p role="status" className="text-md text-fg">
              Password changed {changedOn}. Your other devices were signed out.
            </p>
          )}
          {isSet && (
            <AuthField id={`${ids}-current`} label="Current password">
              <Input
                id={`${ids}-current`}
                type="password"
                autoComplete="current-password"
                value={current}
                disabled={change.isPending}
                {...(field.currentIncorrect === true
                  ? { 'aria-invalid': true, 'aria-describedby': `${ids}-current-error` }
                  : {})}
                onChange={(event) => {
                  setCurrent(event.target.value);
                }}
              />
              {field.currentIncorrect === true && (
                <span id={`${ids}-current-error`} role="alert" className="text-sm text-bad-ink">
                  That is not your current password.
                </span>
              )}
            </AuthField>
          )}
          <PasswordField
            id={`${ids}-new`}
            label="New password"
            value={next}
            onChange={setNext}
            disabled={change.isPending}
            {...(field.newPassword === undefined
              ? {}
              : { error: passwordProblemMessage(field.newPassword) })}
          />
          {other === undefined ? null : <AuthError>{other}</AuthError>}
          {stepUp.prompt}
          <div>
            <WriteGate>
              {(disabled) => (
                <Button
                  type="submit"
                  variant="primary"
                  disabled={disabled || change.isPending || !ready}
                >
                  {isSet ? 'Change password' : 'Set password'}
                </Button>
              )}
            </WriteGate>
          </div>
        </form>
      )}
      {accountRequired.dialog}
    </AccountCard>
  );
}
