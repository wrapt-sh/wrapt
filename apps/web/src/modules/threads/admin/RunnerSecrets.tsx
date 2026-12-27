import type { RunnerProfile } from '@wrapt/api-client/platform';
import {
  Button,
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Pill,
  Textarea,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Info, Lock } from 'lucide-react';
import { useId, useRef, useState } from 'react';
import { guardedMutationFn, notify, useStepUp } from '@/shell/sdk';
import { Section } from '../context/Section';
import { refreshThreads } from '../context/write';
import { Field, Shell } from './DialogParts';
import { runnerSecretNamesQuery } from './queries';
import { deleteRunnerSecret, setRunnerSecret } from './requests';
import { secretRefusal } from './runner-copy';
import { entriesOf, storeName } from './runner-format';
import { Faint, Mono, Note } from './RunnerParts';
import { useRunnerWrite } from './runner-write';

/** The server refuses a value longer than this (bytes). */
const MAX_VALUE_BYTES = 64 * 1024;

type Asked = { kind: 'set'; secret: string; rotate: boolean } | { kind: 'delete'; secret: string };
/** An opened dialog: `key` is its own number, so a late completion can tell it is no longer open. */
type Open = Asked & { key: number };

/** A `store:` name the profile references, with the setting it fills. */
interface Named {
  setting: string;
  name: string;
}

/**
 * The Secrets section of the runner drawer (OS4b-5, mockup `rnSecrets`): the `store:` names the
 * profile references with a Set or Missing state, the names set that nothing references, and the
 * `env:` and `file:` references, which stay read-only because they live on the controller. A value
 * is typed into the dialog only; it is never listed, prefilled or shown again.
 */
export function RunnerSecrets({ runner }: { runner: RunnerProfile }) {
  const names = useQuery(runnerSecretNamesQuery(runner.name));
  const stepUp = useStepUp();
  const [dialog, setDialog] = useState<Open | null>(null);
  const seq = useRef(0);
  const current = useRef<number | null>(null);
  const [done, setDone] = useState<string | null>(null);
  const refs = entriesOf(runner.secret_refs);
  const stored = names.data?.names;
  const named = refs.flatMap(([setting, reference]): Named[] => {
    const name = storeName(reference);
    return name === null ? [] : [{ setting, name }];
  });
  const local = refs.filter(([, reference]) => storeName(reference) === null);
  const used = named.map((n) => n.name);
  const loose = (stored ?? []).filter((n) => !used.includes(n));
  const empty = refs.length === 0 && loose.length === 0;
  const anyMissing = stored !== undefined && named.some((n) => !stored.includes(n.name));

  const ask = (next: Asked) => {
    stepUp.dismiss();
    setDone(null);
    seq.current += 1;
    current.current = seq.current;
    setDialog({ ...next, key: seq.current });
  };
  /** Closes dialog `key` only; a request that outlived its dialog must not touch a newer one. */
  const close = (key: number) => {
    if (current.current !== key) return;
    current.current = null;
    setDialog(null);
  };
  const finish = (key: number, message: string) => {
    if (current.current !== key) return;
    current.current = null;
    setDialog(null);
    setDone(message);
    notify({ title: message.replace(/\.$/, '') });
  };

  const row = (name: string, label: string, referenced: boolean) => {
    const state = stored === undefined ? null : stored.includes(name) ? 'set' : 'missing';
    return (
      <li
        key={`${label}:${name}`}
        className="flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-[7px] text-[12.5px]"
      >
        <span className="min-w-0 flex-1 break-words">
          <Mono>{name}</Mono>
          {label === '' ? null : <span className="text-xs text-fg-2">{` ${label}`}</span>}
        </span>
        {state === 'set' ? <Pill variant="run">Set</Pill> : null}
        {state === 'missing' ? <Pill variant="idle">Missing</Pill> : null}
        {state === 'set' && !referenced ? <Pill variant="idle">Not referenced</Pill> : null}
        {state === 'set' && referenced ? (
          <Button
            size="sm"
            aria-label={`Rotate ${name}`}
            onClick={() => {
              ask({ kind: 'set', secret: name, rotate: true });
            }}
          >
            Rotate
          </Button>
        ) : null}
        {state === 'missing' || (state === null && names.isError) ? (
          <Button
            size="sm"
            variant="primary"
            aria-label={`Set ${name}`}
            onClick={() => {
              ask({ kind: 'set', secret: name, rotate: false });
            }}
          >
            Set
          </Button>
        ) : null}
        {state === 'set' ? (
          <Button
            size="sm"
            aria-label={`Delete ${name}`}
            onClick={() => {
              ask({ kind: 'delete', secret: name });
            }}
          >
            Delete
          </Button>
        ) : null}
      </li>
    );
  };

  return (
    <Section title="Secrets">
      <div className="flex flex-col gap-2">
        {stepUp.prompt}
        {done ? <Note icon={Lock}>{done}</Note> : null}
        {empty && names.isPending ? null : empty && !names.isError ? (
          <p className="text-sm text-fg-2">
            None. Name a stored secret in Edit as <Mono>store:NAME</Mono>, then set its value here.
          </p>
        ) : (
          <>
            {names.isError ? (
              <Note icon={Info} warn>
                Could not load the stored secret names.
              </Note>
            ) : null}
            {named.length > 0 || loose.length > 0 ? (
              <ul aria-label="Stored secrets" className="flex flex-col gap-1.5">
                {named.map((n) => row(n.name, n.setting, true))}
                {loose.map((n) => row(n, '', false))}
              </ul>
            ) : null}
            {anyMissing ? (
              <Note icon={Info} warn>
                A missing secret stops this runner from starting threads that need it. Set its
                value.
              </Note>
            ) : null}
            {local.length > 0 ? (
              <>
                <dl className="grid grid-cols-[120px_minmax(0,1fr)] items-center gap-x-2.5 gap-y-1.25 text-sm">
                  {local.map(([setting, reference]) => (
                    <div key={setting} className="contents">
                      <dt className="text-fg-2">{setting}</dt>
                      <dd className="min-w-0 break-words">
                        <Mono>{reference}</Mono>
                      </dd>
                    </div>
                  ))}
                </dl>
                <p className="text-sm text-fg-2">
                  References only. The control plane reads the value itself, from its own
                  environment or files.
                </p>
              </>
            ) : null}
            <p className="text-sm text-fg-2">
              A stored value is write only: Wrapt never shows it again.
            </p>
          </>
        )}
      </div>
      {dialog?.kind === 'set' ? (
        <SecretDialog
          runner={runner.name}
          secret={dialog.secret}
          rotate={dialog.rotate}
          onClose={() => {
            close(dialog.key);
          }}
          onStepUp={(error) => current.current === dialog.key && stepUp.handle(error)}
          onDone={(message) => {
            finish(dialog.key, message);
          }}
        />
      ) : null}
      {dialog?.kind === 'delete' ? (
        <SecretDeleteDialog
          runner={runner.name}
          secret={dialog.secret}
          used={used.includes(dialog.secret)}
          onClose={() => {
            close(dialog.key);
          }}
          onStepUp={(error) => current.current === dialog.key && stepUp.handle(error)}
          onDone={(message) => {
            finish(dialog.key, message);
          }}
        />
      ) : null}
    </Section>
  );
}

interface DialogProps {
  runner: string;
  secret: string;
  onClose: () => void;
  /** Shows the sign-in prompt and returns true when `error` asks for a recent sign-in. */
  onStepUp: (error: unknown) => boolean;
  onDone: (message: string) => void;
}

/**
 * Set or Rotate (mockup `MODALS.runnersecret`). The value lives in this component's state only, is
 * sent unchanged (no trim, line breaks kept) and never reaches a query, a mutation or a log: the
 * request is a plain call through the write guard, not a cached mutation.
 */
function SecretDialog({
  runner,
  secret,
  rotate,
  onClose,
  onStepUp,
  onDone,
}: DialogProps & { rotate: boolean }) {
  const id = useId();
  const [value, setValue] = useState('');
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const verb = rotate ? 'Rotate' : 'Set';
  const submit = () => {
    setFailure(null);
    if (value === '') {
      setFailure('Enter a value.');
      return;
    }
    if (new TextEncoder().encode(value).length > MAX_VALUE_BYTES) {
      setFailure('The value is longer than 64 KiB.');
      return;
    }
    setBusy(true);
    const send = guardedMutationFn<string, undefined>(async (next) => {
      await setRunnerSecret(runner, secret, next);
      return undefined;
    });
    void send(value).then(
      () => {
        refreshThreads();
        onDone(`${secret} is ${rotate ? 'rotated' : 'set'}.`);
      },
      (error: unknown) => {
        setBusy(false);
        if (onStepUp(error)) {
          onClose();
          return;
        }
        setFailure(secretRefusal(error, 'Could not store the value.'));
      },
    );
  };
  return (
    <Shell
      title={`${verb} ${secret}`}
      description={`${runner} · the value is stored sealed and never shown again.`}
      onClose={onClose}
      onSubmit={submit}
      submit={`${verb} secret`}
      busy={busy}
      error={failure}
    >
      <Field
        label="Value"
        htmlFor={`${id}-value`}
        hint="Masked as you type. Line breaks are kept, so a kubeconfig can be pasted whole."
      >
        <Textarea
          id={`${id}-value`}
          className="font-mono [-webkit-text-security:disc]"
          rows={4}
          autoComplete="off"
          autoCapitalize="off"
          spellCheck={false}
          value={value}
          onChange={(event) => {
            setValue(event.target.value);
          }}
        />
      </Field>
      {rotate ? (
        <Note icon={Info}>
          The new value replaces the old one at once. A running controller picks it up the next time
          it starts.
        </Note>
      ) : null}
    </Shell>
  );
}

/** Delete secret (mockup `MODALS.runnersecretdel`): says whether the profile still names it. */
function SecretDeleteDialog({
  runner,
  secret,
  used,
  onClose,
  onStepUp,
  onDone,
}: DialogProps & { used: boolean }) {
  const [failure, setFailure] = useState<string | null>(null);
  const remove = useRunnerWrite(() => deleteRunnerSecret(runner, secret));
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>
            Delete <span className="font-mono">{secret}</span>?
          </DialogTitle>
          <Faint>{runner}</Faint>
        </DialogHeader>
        <div className="flex flex-col gap-3 px-5 py-3">
          <Note icon={Info} warn>
            {used ? (
              <>
                <b>
                  {`${runner} still names `}
                  <Mono>{`store:${secret}`}</Mono>.
                </b>
                {' Threads that need it cannot start until you set a new value.'}
              </>
            ) : (
              'Nothing references this secret.'
            )}
            {' The value cannot be recovered.'}
          </Note>
          {failure ? (
            <p role="alert" className="text-md text-bad-ink">
              {failure}
            </p>
          ) : null}
        </div>
        <DialogFooter>
          <Button type="button" onClick={onClose}>
            Cancel
          </Button>
          <Button
            type="button"
            variant="primary"
            className="border-bad-ink bg-bad-ink text-on-primary hover:border-bad-ink hover:bg-bad-ink"
            disabled={remove.isPending}
            onClick={() => {
              setFailure(null);
              remove.mutate(undefined, {
                onSuccess: () => {
                  onDone(`${secret} is deleted.`);
                },
                onError: (error) => {
                  if (onStepUp(error)) {
                    onClose();
                    return;
                  }
                  setFailure(secretRefusal(error, 'Could not delete the secret.'));
                },
              });
            }}
          >
            Delete secret
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
