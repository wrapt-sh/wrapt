import { Icon, Input, SegmentedControl, Textarea } from '@wrapt/ui';
import { toApiError } from '@wrapt/api-client/query';
import { Suspense, useId, useState } from 'react';
import { ChevronDown, ChevronRight } from 'lucide-react';
import { PeoplePicker, guardedMutationFn, notify, useStepUp } from '@/shell/sdk';
import { usePoolBuckets } from './use-pool';
import { errorDetail, problemReason } from '../errors';
import { fieldErrors } from '../form-errors';
import { acceptPooled, createBucket, setBucketCredential, updateBucket } from '../requests';
import type { PoolDialog } from './dialog-types';
import type { BucketProvider, BucketSharing, CredentialType, PoolBucket } from '../types';
import { useMutation } from '@tanstack/react-query';
import { Field, Shell } from './DialogParts';
import { invalidatePool, invalidatePoolAcceptance } from './invalidation';
import { removeBucket } from './requests';

/** A write for a dialog: through the write guard, the pool refetched, the dialog closed on success. */
function useDialogWrite<V, R>(
  run: (vars: V) => Promise<R>,
  onDone: (result: R) => void,
  invalidate: () => Promise<void> = invalidatePool,
) {
  return useMutation<R, Error, V>({
    mutationFn: guardedMutationFn(run),
    // A refused form is shown at once; the person retries.
    retry: false,
    onSuccess: (result) => {
      void invalidate();
      onDone(result);
    },
  });
}

const PROVIDERS = [
  { value: 'anthropic', label: 'Claude' },
  { value: 'openai', label: 'Codex' },
  { value: 'anthropic_api', label: 'Anthropic API key' },
  { value: 'openai_api', label: 'OpenAI API key' },
] as const;

/** What each provider's credential is and how the dialogs ask for it (mockup `account`, OS5c-1). */
const CREDENTIAL: Record<
  BucketProvider,
  {
    type: CredentialType;
    placeholder: string;
    plan: string;
    /** The Set credential field's label and hint. */
    field: string;
    fieldHint: string;
    /** An API key, billed per use: OpenCode's; it says nothing about its account. */
    apiKey: boolean;
  }
> = {
  anthropic: {
    type: 'claude_oauth_token',
    placeholder: 'sk-ant-oat01-…  or the credentials file of Claude Code',
    plan: 'Claude Max',
    field: 'OAuth token',
    fieldHint: 'The token, or the credentials file of Claude Code.',
    apiKey: false,
  },
  openai: {
    type: 'codex_auth_json',
    placeholder: 'The contents of auth.json',
    plan: 'ChatGPT Pro',
    field: 'auth.json contents',
    fieldHint: 'The contents of Codex auth.json.',
    apiKey: false,
  },
  anthropic_api: {
    type: 'anthropic_api_key',
    placeholder: 'sk-ant-api03-…',
    plan: 'API key',
    field: 'API key',
    fieldHint: 'An Anthropic API key. It is billed per use and used by OpenCode threads.',
    apiKey: true,
  },
  openai_api: {
    type: 'openai_api_key',
    placeholder: 'sk-proj-…',
    plan: 'API key',
    field: 'API key',
    fieldHint: 'An OpenAI API key. It is billed per use and used by OpenCode threads.',
    apiKey: true,
  },
};
const SHARING = [
  { value: 'pooled', label: 'Shared by everyone' },
  { value: 'org_seat', label: 'Company seat' },
  { value: 'personal', label: 'Personal seat' },
] as const;

/** The hint under Label, Plan and Account email: what the server fills in when they are left empty. */
const FILLED_FROM_CREDENTIAL = 'Filled in from the credential when left empty';

export function AddAccountDialog({
  onClose,
  onAdded,
}: {
  onClose: () => void;
  /** A pooled account was created: the section asks for the acceptance when none is recorded. */
  onAdded: () => void;
}) {
  const ids = useId();
  const [provider, setProvider] = useState<BucketProvider>('anthropic');
  const [sharing, setSharing] = useState<BucketSharing>('pooled');
  const [holder, setHolder] = useState<string | null>(null);
  const [secret, setSecret] = useState('');
  const [showDetails, setShowDetails] = useState(false);
  const [label, setLabel] = useState('');
  const [plan, setPlan] = useState('');
  const [email, setEmail] = useState('');
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [failure, setFailure] = useState<string | null>(null);
  const add = useDialogWrite(
    () =>
      createBucket({
        provider,
        sharing,
        // The credential is optional: an account without one shows "Set credential" in the list.
        ...(secret.trim() !== ''
          ? {
              credential: { credential_type: CREDENTIAL[provider].type, secret },
            }
          : {}),
        ...(label.trim() ? { label: label.trim() } : {}),
        ...(plan.trim() ? { plan: plan.trim() } : {}),
        ...(email.trim() ? { account_email: email.trim() } : {}),
        ...(sharing !== 'pooled' && holder ? { holder_id: holder } : {}),
      }),
    (bucket) => {
      setSecret('');
      onClose();
      if (bucket.sharing === 'pooled') onAdded();
    },
  );
  const submit = () => {
    setErrors({});
    setFailure(null);
    add.mutate(undefined, {
      onError: (error) => {
        setSecret('');
        const fields = fieldErrors(error);
        setErrors(fields);
        if (['label', 'plan', 'account_email'].some((k) => fields[k] !== undefined))
          setShowDetails(true);
        if (Object.keys(fields).length === 0)
          setFailure(
            problemReason(error) === 'seat_store_unconfigured'
              ? 'The seat store is not configured, so credentials cannot be saved yet.'
              : errorDetail(error, 'Could not add the account.'),
          );
      },
    });
  };
  const credentialError = errors['credential/secret'] ?? errors['secret'];
  return (
    <Shell
      title="Add account"
      description="A Claude or Codex subscription, or an API key for OpenCode, that any thread can use."
      onClose={onClose}
      onSubmit={submit}
      submit="Add account"
      busy={add.isPending}
      error={failure}
    >
      <Field label="Provider" error={errors['provider']}>
        <SegmentedControl
          label="Provider"
          options={PROVIDERS}
          value={provider}
          onValueChange={setProvider}
        />
      </Field>
      <Field label="Sharing" error={errors['sharing']}>
        <SegmentedControl
          label="Sharing"
          options={SHARING}
          value={sharing}
          onValueChange={setSharing}
        />
      </Field>
      {sharing !== 'pooled' ? (
        <Field label="Holder" error={errors['holder_id']}>
          <Suspense fallback={<span className="text-sm text-fg-3">Loading people…</span>}>
            <PeoplePicker
              label="Holder"
              placeholder="Choose the person"
              value={holder}
              onChange={setHolder}
            />
          </Suspense>
        </Field>
      ) : null}
      <Field
        label="Credential"
        htmlFor={`${ids}-secret`}
        error={credentialError}
        hint={
          CREDENTIAL[provider].apiKey
            ? 'Paste an API key from the vendor’s console. It is billed per use and used by OpenCode threads. You can also add it later.'
            : `Paste the token, or the credentials file of Claude Code / Codex auth.json. We read the plan and account email from it. You can also add it later. ${
                provider === 'anthropic'
                  ? 'To get a token, run claude setup-token in a terminal and paste what it prints.'
                  : 'To get the file, sign in with the Codex CLI and paste the contents of ~/.codex/auth.json.'
              }`
        }
      >
        <Textarea
          id={`${ids}-secret`}
          rows={4}
          autoComplete="off"
          spellCheck={false}
          className="font-mono"
          value={secret}
          aria-invalid={credentialError !== undefined}
          placeholder={CREDENTIAL[provider].placeholder}
          onChange={(e) => {
            setSecret(e.target.value);
          }}
        />
      </Field>
      <div>
        <button
          type="button"
          aria-expanded={showDetails}
          className="flex items-center gap-1 text-md font-medium text-fg-2 hover:text-fg"
          onClick={() => {
            setShowDetails((v) => !v);
          }}
        >
          <Icon icon={showDetails ? ChevronDown : ChevronRight} size={14} />
          Details (optional)
        </button>
        {showDetails ? (
          <div className="mt-2 flex flex-col gap-3">
            <Field
              label="Label"
              htmlFor={`${ids}-label`}
              error={errors['label']}
              hint={`${FILLED_FROM_CREDENTIAL}. Lowercase letters, digits and hyphens, such as claude-pool-05.`}
            >
              <Input
                id={`${ids}-label`}
                value={label}
                autoComplete="off"
                aria-invalid={errors['label'] !== undefined}
                onChange={(e) => {
                  setLabel(e.target.value);
                }}
              />
            </Field>
            <Field
              label="Plan"
              htmlFor={`${ids}-plan`}
              error={errors['plan']}
              hint={CREDENTIAL[provider].apiKey ? 'Billed per use' : FILLED_FROM_CREDENTIAL}
            >
              <Input
                id={`${ids}-plan`}
                value={plan}
                autoComplete="off"
                placeholder={CREDENTIAL[provider].plan}
                onChange={(e) => {
                  setPlan(e.target.value);
                }}
              />
            </Field>
            {CREDENTIAL[provider].apiKey ? null : (
              <Field
                label="Account email"
                htmlFor={`${ids}-email`}
                error={errors['account_email']}
                hint={FILLED_FROM_CREDENTIAL}
              >
                <Input
                  id={`${ids}-email`}
                  type="email"
                  value={email}
                  autoComplete="off"
                  placeholder="alice@acme.example"
                  onChange={(e) => {
                    setEmail(e.target.value);
                  }}
                />
              </Field>
            )}
          </div>
        ) : null}
      </div>
    </Shell>
  );
}

export function CredentialDialog({ bucket, onClose }: { bucket: PoolBucket; onClose: () => void }) {
  const id = useId();
  const [secret, setSecret] = useState('');
  const [failure, setFailure] = useState<string | null>(null);
  const type = CREDENTIAL[bucket.provider].type;
  const set = useDialogWrite(
    () => setBucketCredential(bucket.id, { credential_type: type, secret }),
    (updated) => {
      setSecret('');
      onClose();
      // A rotated credential of another account is saved, and the admin is told.
      if (updated?.account_warning)
        notify({ title: `Check ${bucket.label}`, description: updated.account_warning });
    },
  );
  const submit = () => {
    setFailure(null);
    set.mutate(undefined, {
      onError: (error) => {
        setSecret('');
        setFailure(
          problemReason(error) === 'seat_store_unconfigured'
            ? 'The seat store is not configured, so credentials cannot be saved yet.'
            : (fieldErrors(error)['secret'] ??
                errorDetail(error, 'Could not save the credential.')),
        );
      },
    });
  };
  return (
    <Shell
      title={`Set credential for ${bucket.label}`}
      description="The secret is stored encrypted and never shown again."
      onClose={onClose}
      onSubmit={submit}
      submit="Save credential"
      busy={set.isPending || secret === ''}
      error={failure}
    >
      {bucket.credential ? (
        <p className="text-sm text-fg-2">
          Current credential: <span className="font-mono">{bucket.credential.fingerprint}</span>
        </p>
      ) : null}
      <Field
        label={CREDENTIAL[bucket.provider].field}
        htmlFor={id}
        hint={CREDENTIAL[bucket.provider].fieldHint}
      >
        <Input
          id={id}
          type="password"
          autoComplete="off"
          spellCheck={false}
          value={secret}
          onChange={(e) => {
            setSecret(e.target.value);
          }}
        />
      </Field>
    </Shell>
  );
}

export function SlotsDialog({ bucket, onClose }: { bucket: PoolBucket; onClose: () => void }) {
  const id = useId();
  const [slots, setSlots] = useState(String(bucket.slots));
  const [failure, setFailure] = useState<string | null>(null);
  const [error, setError] = useState<string | undefined>();
  // After a 412 the pool is refetched; the retry must carry the version it now holds, not the
  // one this dialog opened with.
  const pool = usePoolBuckets();
  const version = pool.data?.find((b) => b.id === bucket.id)?.version ?? bucket.version;
  const save = useDialogWrite(
    () => updateBucket(bucket.id, version, { slots: Number(slots) }),
    onClose,
  );
  const submit = () => {
    setFailure(null);
    setError(undefined);
    save.mutate(undefined, {
      onError: (e) => {
        if (toApiError(e).kind === 'version_conflict') {
          void invalidatePool();
          setFailure('This account changed; try again');
        } else {
          setError(fieldErrors(e)['slots']);
          if (fieldErrors(e)['slots'] === undefined)
            setFailure(errorDetail(e, 'Could not save the slots.'));
        }
      },
    });
  };
  return (
    <Shell
      title={`Edit slots for ${bucket.label}`}
      onClose={onClose}
      onSubmit={submit}
      submit="Save"
      busy={save.isPending}
      error={failure}
    >
      <Field
        label="Slots"
        htmlFor={id}
        error={error}
        hint="How many threads can use this account at once."
      >
        <Input
          id={id}
          type="number"
          min={1}
          max={20}
          value={slots}
          aria-invalid={error !== undefined}
          onChange={(e) => {
            setSlots(e.target.value);
          }}
        />
      </Field>
    </Shell>
  );
}

export function EditAccountDialog({
  bucket,
  onClose,
}: {
  bucket: PoolBucket;
  onClose: () => void;
}) {
  const ids = useId();
  const [plan, setPlan] = useState(bucket.plan);
  const [email, setEmail] = useState(bucket.account_email ?? '');
  const [failure, setFailure] = useState<string | null>(null);
  const [errors, setErrors] = useState<Record<string, string>>({});
  // After a 412 the pool is refetched; the retry carries the version it now holds.
  const pool = usePoolBuckets();
  const version = pool.data?.find((b) => b.id === bucket.id)?.version ?? bucket.version;
  const save = useDialogWrite(
    () =>
      updateBucket(bucket.id, version, {
        // An empty plan returns it to the credential's detection.
        ...(plan.trim() !== bucket.plan ? { plan: plan.trim() } : {}),
        // An emptied email is sent as an explicit null: it clears the email.
        ...(email.trim() !== (bucket.account_email ?? '')
          ? { account_email: email.trim() === '' ? null : email.trim() }
          : {}),
      }),
    onClose,
  );
  const submit = () => {
    setFailure(null);
    setErrors({});
    save.mutate(undefined, {
      onError: (e) => {
        if (toApiError(e).kind === 'version_conflict') {
          void invalidatePool();
          setFailure('This account changed; try again');
          return;
        }
        const fields = fieldErrors(e);
        setErrors(fields);
        if (Object.keys(fields).length === 0)
          setFailure(errorDetail(e, 'Could not save the account.'));
      },
    });
  };
  return (
    <Shell
      title={`Edit ${bucket.label}`}
      onClose={onClose}
      onSubmit={submit}
      submit="Save"
      busy={save.isPending}
      error={failure}
    >
      <Field
        label="Plan"
        htmlFor={`${ids}-plan`}
        error={errors['plan']}
        hint={
          bucket.plan_source === 'credential'
            ? 'Detected from the credential'
            : 'Leave empty to use the plan detected from the credential.'
        }
      >
        <Input
          id={`${ids}-plan`}
          value={plan}
          autoComplete="off"
          onChange={(e) => {
            setPlan(e.target.value);
          }}
        />
      </Field>
      <Field
        label="Account email"
        htmlFor={`${ids}-email`}
        error={errors['account_email']}
        hint="Leave empty to clear it."
      >
        <Input
          id={`${ids}-email`}
          type="email"
          value={email}
          autoComplete="off"
          placeholder="alice@acme.example"
          onChange={(e) => {
            setEmail(e.target.value);
          }}
        />
      </Field>
    </Shell>
  );
}

export function AcceptanceDialog({ onClose }: { onClose: () => void }) {
  const ids = useId();
  const [note, setNote] = useState('');
  const [reference, setReference] = useState('');
  const [failure, setFailure] = useState<string | null>(null);
  const stepUp = useStepUp();
  const accept = useDialogWrite(
    () =>
      acceptPooled({
        ...(note.trim() ? { note: note.trim() } : {}),
        ...(reference.trim() ? { reference: reference.trim() } : {}),
      }),
    onClose,
    invalidatePoolAcceptance,
  );
  const submit = () => {
    setFailure(null);
    stepUp.dismiss();
    accept.mutate(undefined, {
      onError: (error) => {
        if (stepUp.handle(error)) return;
        setFailure(errorDetail(error, 'Could not record the acceptance.'));
      },
    });
  };
  return (
    <Shell
      title="Record pooled-login acceptance"
      description="Pooled accounts are not used until an admin accepts shared logins (ADR-0054). Shared logins break the provider's one-person-per-seat terms; record that the owner accepts this risk."
      onClose={onClose}
      onSubmit={submit}
      submit="Record acceptance"
      busy={accept.isPending}
      error={failure}
    >
      {stepUp.prompt}
      <Field label="Note" htmlFor={`${ids}-note`}>
        <Input
          id={`${ids}-note`}
          value={note}
          autoComplete="off"
          onChange={(e) => {
            setNote(e.target.value);
          }}
        />
      </Field>
      <Field
        label="Reference"
        htmlFor={`${ids}-ref`}
        hint="A note, ticket or decision that records the owner's approval."
      >
        <Input
          id={`${ids}-ref`}
          value={reference}
          autoComplete="off"
          onChange={(e) => {
            setReference(e.target.value);
          }}
        />
      </Field>
    </Shell>
  );
}

export function RemoveDialog({ bucket, onClose }: { bucket: PoolBucket; onClose: () => void }) {
  const [failure, setFailure] = useState<string | null>(null);
  const stepUp = useStepUp();
  // After a 412 the pool is refetched; the retry carries the version it now holds.
  const pool = usePoolBuckets();
  const version = pool.data?.find((b) => b.id === bucket.id)?.version ?? bucket.version;
  const remove = useDialogWrite(() => removeBucket(bucket.id, version), onClose);
  const submit = () => {
    setFailure(null);
    stepUp.dismiss();
    remove.mutate(undefined, {
      onError: (error) => {
        if (stepUp.handle(error)) return;
        if (toApiError(error).kind === 'version_conflict') {
          void invalidatePool();
          setFailure('This account changed; try again');
        } else if (problemReason(error) === 'bucket_in_use')
          setFailure(
            'A thread is using this account now. Drain it, and remove it when it is free.',
          );
        else setFailure(errorDetail(error, 'Could not remove the account.'));
      },
    });
  };
  return (
    <Shell
      title="Remove account"
      description={`Remove ${bucket.label}? Threads stop using it; its history stays.`}
      onClose={onClose}
      onSubmit={submit}
      submit="Remove"
      busy={remove.isPending}
      error={failure}
    >
      {stepUp.prompt}
    </Shell>
  );
}

export function PoolDialogHost({
  dialog,
  onClose,
  onPooledAdded,
}: {
  dialog: PoolDialog;
  onClose: () => void;
  onPooledAdded: () => void;
}) {
  switch (dialog.kind) {
    case 'add':
      return <AddAccountDialog onClose={onClose} onAdded={onPooledAdded} />;
    case 'accept':
      return <AcceptanceDialog onClose={onClose} />;
    case 'credential':
      return <CredentialDialog bucket={dialog.bucket} onClose={onClose} />;
    case 'edit':
      return <EditAccountDialog bucket={dialog.bucket} onClose={onClose} />;
    case 'slots':
      return <SlotsDialog bucket={dialog.bucket} onClose={onClose} />;
    case 'remove':
      return <RemoveDialog bucket={dialog.bucket} onClose={onClose} />;
  }
}
