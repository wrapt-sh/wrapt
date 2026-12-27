import { Input } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { patchImportObject } from '../../api';
import type { AdObject } from '../../types';
import { actionErrorText } from '../action-error';
import { LifecycleDialog } from '../LifecycleDialog';
import { Field } from '../NewCampaignDialog';

export const IGNORE_REASON_MAX = 500;

/**
 * Ignore an ad campaign or ad set (mockup `MODALS.cpAdIgnore`): a reason is required, at most 500
 * characters. An ignored object leaves the queue and is counted under Ignored.
 */
export function IgnoreDialog({
  object,
  onClose,
  onIgnored,
}: {
  object: AdObject;
  onClose: () => void;
  onIgnored: () => void;
}) {
  const id = useId();
  const [reason, setReason] = useState('');
  const [error, setError] = useState<string>();

  const ignore = useMutation({
    mutationFn: (text: string) =>
      patchImportObject(object.id, { ignored: true, ignore_reason: text }),
    onSuccess: () => {
      onIgnored();
    },
    onError: (e) => {
      setError(actionErrorText(e));
    },
  });

  const submit = (): void => {
    setError(undefined);
    const text = reason.trim();
    if (text === '') {
      setError('Say why it is ignored.');
      return;
    }
    ignore.mutate(text);
  };

  return (
    <LifecycleDialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
      title={`Ignore “${object.name}”?`}
      subtitle="It stops appearing in the queue and is counted under Ignored. You can take it back at any time."
      submitLabel="Ignore"
      pending={ignore.isPending}
      error={error}
      onSubmit={submit}
    >
      <Field label="Reason (required)" id={`${id}-reason`}>
        <Input
          id={`${id}-reason`}
          maxLength={IGNORE_REASON_MAX}
          value={reason}
          placeholder="For example: internal test, spend belongs to another team"
          aria-invalid={error !== undefined && reason.trim() === '' ? true : undefined}
          onChange={(event) => {
            setReason(event.target.value);
          }}
        />
      </Field>
    </LifecycleDialog>
  );
}
