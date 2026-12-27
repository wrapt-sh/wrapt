import { ApiError } from '@wrapt/api-client/query';
import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { useStepUp } from '@/shell/auth/StepUp';
import { AuthError, AuthNote } from '@/shell/onboarding/public/AuthCard';
import { useShellServices } from '@/shell/services';
import { LoadingState } from '@/shell/states/States';
import { writeErrorMessage } from '@/shell/states/write-error';
import type { MailPatchFields, MailTestResult } from './api';
import { MAIL_COPY } from './copy';
import { MailFields } from './MailFields';
import { mailDeliveryQuery, useSaveMailDelivery, useSendMailTest } from './queries';

/** The words for a failed save: the closed reasons the server gives, then the generic message. */
export function saveErrorMessage(error: unknown): string {
  if (error instanceof ApiError) {
    if (error.code === 'mail_set_in_config') return MAIL_COPY.setInConfig;
    if (error.code === 'vault_unavailable') return MAIL_COPY.noVaultSave;
    if (error.kind === 'validation') {
      const details = (error.problem?.errors ?? [])
        .map((e) => e.message)
        .filter((m): m is string => typeof m === 'string' && m !== '');
      if (details.length > 0) return details.join(' ');
    }
  }
  return writeErrorMessage(error, 'save the email delivery settings');
}

/** The words for a failed test request (the test result itself carries its own code). */
export function testErrorMessage(error: unknown): string {
  if (error instanceof ApiError && error.kind === 'rate_limited') {
    const seconds =
      error.retryAfterMs === undefined ? null : Math.max(1, Math.ceil(error.retryAfterMs / 1000));
    return seconds === null
      ? 'Too many test messages. Try again in a moment.'
      : `Too many test messages. Try again in ${String(seconds)} seconds.`;
  }
  return writeErrorMessage(error, 'send the test message');
}

export interface MailDeliveryFormProps {
  /** Where a sign-in for a fresh session comes back to. */
  returnTo: string;
  /** Prefix of the field ids. */
  idPrefix: string;
}

/**
 * The instance's email delivery form, in Admin, Email delivery. `GET /admin/mail` once per visit; a save sends the version it was read at, and a
 * stale one (412) reads the latest again and says so. A save and a test need a recent sign-in:
 * the shell's step-up prompt appears where the action was. No secret is ever read back.
 */
export function MailDeliveryForm({ returnTo, idPrefix }: MailDeliveryFormProps) {
  const { api } = useShellServices();
  const query = useQuery(mailDeliveryQuery(api));
  const save = useSaveMailDelivery();
  const test = useSendMailTest();
  const stepUp = useStepUp(returnTo);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [result, setResult] = useState<MailTestResult | null>(null);
  const [saved, setSaved] = useState(false);
  // A new value forms the fields again: a typed password never outlives its save.
  const [generation, setGeneration] = useState(0);

  if (query.isPending) return <LoadingState label="Loading email delivery" />;
  if (query.isError) return <AuthError>{MAIL_COPY.loadError}</AuthError>;
  const status = query.data;

  const onSave = (fields: MailPatchFields) => {
    setError(null);
    setNotice(null);
    setResult(null);
    setSaved(false);
    save.mutate(
      { version: status.version, fields },
      {
        onSuccess: () => {
          stepUp.dismiss();
          setSaved(true);
          setGeneration((n) => n + 1);
        },
        onError: (failure) => {
          if (stepUp.handle(failure)) return;
          if (failure instanceof ApiError && failure.kind === 'version_conflict') {
            // The settings are read again when the save settles; the form starts from them.
            setNotice(MAIL_COPY.stale);
            setGeneration((n) => n + 1);
            return;
          }
          if (failure instanceof ApiError && failure.code === 'mail_set_in_config') {
            setNotice(MAIL_COPY.setInConfig);
            setGeneration((n) => n + 1);
            return;
          }
          if (failure instanceof ApiError && failure.code === 'vault_unavailable') {
            // The typed password cannot be stored and will not be retried as it is: the fields
            // form again so it does not stay on screen, and the reason is shown.
            setGeneration((n) => n + 1);
          }
          setError(saveErrorMessage(failure));
        },
      },
    );
  };

  const onTest = () => {
    setError(null);
    setResult(null);
    test.mutate(undefined, {
      onSuccess: (answer) => {
        stepUp.dismiss();
        setResult(answer);
      },
      onError: (failure) => {
        if (!stepUp.handle(failure)) setError(testErrorMessage(failure));
      },
    });
  };

  return (
    <div data-panel="mail-delivery" className="flex flex-col gap-3.5">
      {notice === null ? null : <AuthNote role="status">{notice}</AuthNote>}
      <MailFields
        key={`${String(status.version)}-${String(generation)}`}
        status={status}
        idPrefix={idPrefix}
        saving={save.isPending}
        testing={test.isPending}
        testResult={result}
        error={error}
        saved={saved}
        onSave={onSave}
        onTest={onTest}
      />
      {stepUp.prompt}
    </div>
  );
}
