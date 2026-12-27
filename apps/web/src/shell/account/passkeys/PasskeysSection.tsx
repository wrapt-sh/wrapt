import { auxKey } from '@wrapt/api-client/query';
import { Button, buttonVariants, Icon, Input } from '@wrapt/ui';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Info, Key, Plus } from 'lucide-react';
import { useCallback, useEffect, useId, useRef, useState, type ReactNode } from 'react';
import type { PlatformApi } from '@/data/api';
import { notify } from '@/data/notify';
import { useShellServices } from '@/shell/services';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { formatDate } from '@/shell/settings/format';
import { SectionFrame } from '@/shell/settings/SectionFrame';
import {
  finishRegistration,
  PasskeyError,
  removePasskey,
  renamePasskey,
  startRegistration,
  type PasskeyItem,
} from './passkey-api';
import { passkeysQuery } from './queries';
import { CeremonyError, createPasskey, passkeysAvailable } from './webauthn';

/**
 * Settings, Passkeys (OS6h, ADR-0120 section 3, plan P3, P7, P8; mockup `passkeysBody`). Rows show
 * a name and two dates, never an id. Adding and removing need a fresh sign-in: the server answers
 * `step_up_required` and the section offers "Confirm it is you" (the passkey confirm page, or
 * the password and provider page for a person with no passkey yet), which comes back here.
 */

const PASSKEYS_PATH = '/settings/passkeys';
/** Where a confirmed sign-in lands to start adding (a fresh session needs a fresh page load). */
const ADD_RETURN = `${PASSKEYS_PATH}?add=1`;

export { passkeysQuery };

/** `/login/confirm?return=...`: the passkey confirm page. */
export function confirmHref(returnTo: string): string {
  return `/login/confirm?return=${encodeURIComponent(returnTo)}`;
}

/** `/auth/login?step_up=1&method=other&return=...`: confirm with a password or provider. */
export function otherWayHref(returnTo: string): string {
  return `/auth/login?step_up=1&method=other&return=${encodeURIComponent(returnTo)}`;
}

type Tone = 'info' | 'warn' | 'bad';

const NOTE_TONE: Record<Tone, string> = {
  info: 'bg-sunken',
  warn: 'bg-[color-mix(in_oklab,var(--warn)_14%,var(--surface))]',
  bad: 'bg-[color-mix(in_oklab,var(--bad)_10%,var(--surface))]',
};
const NOTE_ICON: Record<Tone, string> = {
  info: 'text-fg-2',
  warn: 'text-warn-ink',
  bad: 'text-bad-ink',
};

/** `.conn-note` (`.warn`, `.bad`): a quiet note; `bad` is announced as an alert. */
function Note({
  tone = 'info',
  children,
  actions,
}: {
  tone?: Tone;
  children: ReactNode;
  actions?: ReactNode;
}) {
  return (
    <div
      role={tone === 'bad' ? 'alert' : 'status'}
      className={`flex flex-wrap items-center gap-2 rounded-[7px] px-3 py-[9px] text-[12.5px] ${NOTE_TONE[tone]}`}
    >
      <Icon icon={Info} size={14} className={`flex-none ${NOTE_ICON[tone]}`} />
      <span>{children}</span>
      {actions === undefined ? null : (
        <span className="ml-auto flex items-center gap-1.5">{actions}</span>
      )}
    </div>
  );
}

export const COPY = {
  empty:
    'You have no passkeys yet. A passkey lets you sign in with your fingerprint, face or screen lock, or a security key, with no password to type.',
  unsupportedEmpty: 'No passkeys can be added from this address.',
  unsupported: 'Passkeys need HTTPS or localhost. Open Wrapt at its secure address to use them.',
  off: 'Passkey sign-in is turned off for this workspace. You can still remove the passkeys you have.',
  unavailable: 'Passkey sign-in is not turned on for this workspace.',
  stepUp: 'Adding a passkey needs a fresh sign-in.',
  stepUpRemove: 'Removing a passkey needs a fresh sign-in.',
  refused:
    'Your device did not add the passkey. Check that it can hold passkeys, then try again. A security key with no free slot cannot keep one.',
  cancelled: 'Nothing was added. Press Add a passkey to try again.',
  limit: 'You have reached the most passkeys you can keep. Remove one you no longer use first.',
  last: 'This is the only way you can sign in. Add a password or another passkey first.',
  network: 'The server could not be reached. Check your connection and try again.',
  other: 'Something went wrong. Try again.',
  name: 'Use 1 to 60 characters.',
} as const;

type Banner =
  | { kind: 'none' }
  | { kind: 'adding' }
  | { kind: 'stepup'; why: 'add' | 'remove' }
  | { kind: 'note'; tone: Tone; text: string };

type Row =
  | { kind: 'none' }
  | { kind: 'rename'; id: string; error?: string }
  | { kind: 'remove'; id: string; error?: string };

function waitText(seconds: number): string {
  return seconds <= 60 ? 'a minute' : `${String(Math.ceil(seconds / 60))} minutes`;
}

/** The words for a failure of the add flow (never an id or a server string). */
function addFailure(error: unknown): Banner {
  if (error instanceof CeremonyError) {
    if (error.failure === 'cancelled') return { kind: 'note', tone: 'info', text: COPY.cancelled };
    if (error.failure === 'unsupported') {
      return { kind: 'note', tone: 'warn', text: COPY.unsupported };
    }
    return { kind: 'note', tone: 'bad', text: COPY.refused };
  }
  if (error instanceof PasskeyError) {
    switch (error.kind) {
      case 'step_up_required':
        return { kind: 'stepup', why: 'add' };
      case 'passkey_limit':
        return { kind: 'note', tone: 'bad', text: COPY.limit };
      case 'origin_mismatch':
        return { kind: 'note', tone: 'warn', text: COPY.unsupported };
      case 'passkey_failed':
        return { kind: 'note', tone: 'bad', text: COPY.refused };
      case 'throttled':
        return {
          kind: 'note',
          tone: 'warn',
          text: `Too many attempts. Try again in ${waitText(error.retryAfterSeconds ?? 60)}.`,
        };
      case 'network':
        return { kind: 'note', tone: 'bad', text: COPY.network };
      default:
        return { kind: 'note', tone: 'bad', text: COPY.other };
    }
  }
  return { kind: 'note', tone: 'bad', text: COPY.other };
}

export function PasskeysSection() {
  const { api } = useShellServices();
  const queryClient = useQueryClient();
  const query = useQuery(passkeysQuery(api));
  const [banner, setBanner] = useState<Banner>({ kind: 'none' });
  const [row, setRow] = useState<Row>({ kind: 'none' });
  const run = useRef(0);
  const available = passkeysAvailable();

  const refetch = useCallback(
    () => queryClient.invalidateQueries({ queryKey: auxKey('shell', 'passkeys') }),
    [queryClient],
  );

  const add = useCallback(async () => {
    run.current += 1;
    const mine = run.current;
    setBanner({ kind: 'adding' });
    setRow({ kind: 'none' });
    try {
      const { challenge_id, options } = await startRegistration(api);
      const credential = await createPasskey(options);
      if (run.current !== mine) return; // cancelled while the browser prompt was open
      await finishRegistration(api, { challenge_id, credential });
      setBanner({ kind: 'none' });
      notify({ title: 'Passkey added' });
      await refetch();
    } catch (error) {
      if (run.current !== mine) return;
      setBanner(addFailure(error));
    }
  }, [api, refetch]);

  // Back from "Confirm it is you": start adding, once, and drop `?add=1` from the address.
  const started = useRef(false);
  const ready = query.data?.enabled === true && query.data.supported && available;
  useEffect(() => {
    if (started.current || !ready) return;
    if (new URLSearchParams(window.location.search).get('add') !== '1') return;
    started.current = true;
    window.history.replaceState(null, '', PASSKEYS_PATH);
    // Deferred so the state it sets is not set synchronously inside the effect.
    queueMicrotask(() => {
      void add();
    });
  }, [ready, add]);

  const cancelAdd = () => {
    run.current += 1;
    setBanner({ kind: 'none' });
  };

  if (query.isPending) {
    return (
      <SectionFrame title="Passkeys">
        <LoadingState label="Loading passkeys" />
      </SectionFrame>
    );
  }
  if (query.isError) {
    return (
      <SectionFrame title="Passkeys">
        <ErrorState
          title="Couldn't load your passkeys"
          onRetry={() => {
            void query.refetch();
          }}
        />
      </SectionFrame>
    );
  }

  const { enabled, supported, items } = query.data;
  // Nothing to show: the method is off or not usable here, and nothing is kept to remove.
  if (items.length === 0 && !(enabled && supported)) {
    return (
      <SectionFrame title="Passkeys" lead={COPY.unavailable}>
        {null}
      </SectionFrame>
    );
  }

  const canAdd = enabled && supported && available;
  const busy = banner.kind === 'adding' || banner.kind === 'stepup';
  const hasPasskey = items.length > 0;
  // A kept passkey confirms only while the method is on and this browser can use it.
  const confirmTo = (returnTo: string) =>
    hasPasskey && canAdd ? confirmHref(returnTo) : otherWayHref(returnTo);

  let note: ReactNode = null;
  if (banner.kind === 'stepup') {
    const returnTo = banner.why === 'add' ? ADD_RETURN : PASSKEYS_PATH;
    note = (
      <Note
        tone="warn"
        actions={
          <>
            <a
              href={confirmTo(returnTo)}
              className={buttonVariants({ variant: 'primary', size: 'sm' })}
            >
              Confirm it is you
            </a>
            <Button
              size="sm"
              onClick={() => {
                setBanner({ kind: 'none' });
              }}
            >
              Cancel
            </Button>
          </>
        }
      >
        <b>Confirm it is you first.</b> {banner.why === 'add' ? COPY.stepUp : COPY.stepUpRemove}
      </Note>
    );
  } else if (banner.kind === 'adding') {
    note = (
      <div
        role="status"
        className="flex items-center gap-2 rounded-[7px] bg-sunken px-3 py-[9px] text-[12.5px]"
      >
        <Icon icon={Key} size={14} className="flex-none text-fg-2" />
        <div className="flex flex-1 flex-col gap-1.5">
          Waiting for your device...
          <div className="h-1 overflow-hidden rounded-full bg-line">
            <i className="block h-full w-2/5 animate-pulse rounded-[inherit] bg-accent motion-reduce:animate-none" />
          </div>
        </div>
        <Button size="sm" onClick={cancelAdd}>
          Cancel
        </Button>
      </div>
    );
  } else if (banner.kind === 'note') {
    note = <Note tone={banner.tone}>{banner.text}</Note>;
  } else if (!available) {
    note = <Note tone="warn">{COPY.unsupported}</Note>;
  } else if (!enabled) {
    note = <Note>{COPY.off}</Note>;
  } else if (!supported) {
    note = <Note tone="warn">{COPY.unsupported}</Note>;
  }

  return (
    <SectionFrame title="Passkeys">
      <section className="flex flex-col rounded-lg border border-line bg-surface">
        <div className="flex items-center gap-2 border-b border-line px-4 py-3">
          <h3 className="text-md font-semibold">Your passkeys</h3>
          <span className="flex-1" />
          {canAdd ? (
            <Button
              variant="primary"
              size="sm"
              disabled={busy}
              onClick={() => {
                void add();
              }}
            >
              <Icon icon={Plus} size={14} />
              Add a passkey
            </Button>
          ) : null}
        </div>
        <div className="flex flex-col gap-3 px-4 py-3">
          {note}
          {items.length === 0 ? (
            <p className="py-2 text-md text-fg-2">{canAdd ? COPY.empty : COPY.unsupportedEmpty}</p>
          ) : (
            <ul className="m-0 flex list-none flex-col p-0">
              {items.map((item) => (
                <PasskeyRow
                  key={item.id}
                  item={item}
                  api={api}
                  row={row}
                  setRow={setRow}
                  onChanged={refetch}
                  onStepUp={() => {
                    setRow({ kind: 'none' });
                    setBanner({ kind: 'stepup', why: 'remove' });
                  }}
                />
              ))}
            </ul>
          )}
        </div>
      </section>
    </SectionFrame>
  );
}

interface RowProps {
  item: PasskeyItem;
  api: PlatformApi;
  row: Row;
  setRow: (row: Row) => void;
  onChanged: () => Promise<void>;
  onStepUp: () => void;
}

function PasskeyRow({ item, api, row, setRow, onChanged, onStepUp }: RowProps) {
  const inputId = useId();
  const [name, setName] = useState(item.name);
  const [working, setWorking] = useState(false);
  const mine = row.kind !== 'none' && row.id === item.id ? row : undefined;
  const inputRef = useRef<HTMLInputElement>(null);
  const renaming = mine?.kind === 'rename';
  useEffect(() => {
    if (renaming) inputRef.current?.select();
  }, [renaming]);
  const meta = (
    <div className="text-sm text-fg-2">
      Added {formatDate(item.created_at)} · Last used {formatDate(item.last_used_at)}
    </div>
  );

  if (mine?.kind === 'rename') {
    const save = async () => {
      const next = name.trim();
      if (next.length < 1 || next.length > 60) {
        setRow({ kind: 'rename', id: item.id, error: COPY.name });
        return;
      }
      setWorking(true);
      try {
        await renamePasskey(api, item.id, next);
        setRow({ kind: 'none' });
        notify({ title: 'Passkey renamed' });
        await onChanged();
      } catch (error) {
        if (error instanceof PasskeyError && error.kind === 'step_up_required') {
          onStepUp();
        } else {
          setRow({
            kind: 'rename',
            id: item.id,
            error:
              error instanceof PasskeyError && error.kind === 'invalid_name'
                ? COPY.name
                : COPY.other,
          });
        }
      } finally {
        setWorking(false);
      }
    };
    return (
      <li className="flex flex-wrap items-end gap-3 border-b border-line py-3 last:border-b-0">
        <div className="flex min-w-48 flex-1 flex-col gap-[5px]">
          <label htmlFor={inputId} className="text-sm font-medium text-fg-2">
            Passkey name
          </label>
          <Input
            id={inputId}
            ref={inputRef}
            type="text"
            value={name}
            maxLength={60}
            autoComplete="off"
            onChange={(event) => {
              setName(event.target.value);
            }}
            onKeyDown={(event) => {
              if (event.key === 'Enter') void save();
              if (event.key === 'Escape') setRow({ kind: 'none' });
            }}
            {...(mine.error === undefined ? {} : { 'aria-invalid': true })}
          />
          {mine.error === undefined ? null : (
            <p role="alert" className="m-0 text-sm text-bad-ink">
              {mine.error}
            </p>
          )}
        </div>
        <div className="flex gap-1.5">
          <Button
            variant="primary"
            size="sm"
            disabled={working}
            onClick={() => {
              void save();
            }}
          >
            Save
          </Button>
          <Button
            size="sm"
            onClick={() => {
              setRow({ kind: 'none' });
            }}
          >
            Cancel
          </Button>
        </div>
      </li>
    );
  }

  if (mine?.kind === 'remove') {
    const confirm = async () => {
      setWorking(true);
      try {
        await removePasskey(api, item.id);
        setRow({ kind: 'none' });
        notify({ title: 'Passkey removed' });
        await onChanged();
      } catch (error) {
        if (error instanceof PasskeyError && error.kind === 'step_up_required') {
          onStepUp();
        } else {
          setRow({
            kind: 'remove',
            id: item.id,
            error:
              error instanceof PasskeyError && error.kind === 'last_sign_in_method'
                ? COPY.last
                : COPY.other,
          });
        }
      } finally {
        setWorking(false);
      }
    };
    return (
      <li className="flex flex-wrap items-start justify-between gap-3 border-b border-line py-3 last:border-b-0">
        <div>
          <div className="flex items-center gap-1.5 text-md font-medium">
            <Icon icon={Key} size={14} className="text-fg-2" />
            {item.name}
          </div>
          {meta}
        </div>
        <div className="flex gap-1.5">
          <Button
            size="sm"
            onClick={() => {
              setRow({ kind: 'none' });
            }}
          >
            Cancel
          </Button>
          <Button
            size="sm"
            disabled={working}
            onClick={() => {
              void confirm();
            }}
          >
            Remove
          </Button>
        </div>
        <div className="basis-full">
          {mine.error === undefined ? (
            <Note tone="warn">
              Remove <b>{item.name}</b>? You will no longer be able to sign in with it on that
              device.
            </Note>
          ) : (
            <Note tone="bad">{mine.error}</Note>
          )}
        </div>
      </li>
    );
  }

  return (
    <li className="flex flex-wrap items-center justify-between gap-3 border-b border-line py-3 last:border-b-0">
      <div>
        <div className="flex items-center gap-1.5 text-md font-medium">
          <Icon icon={Key} size={14} className="text-fg-2" />
          {item.name}
        </div>
        {meta}
      </div>
      <div className="flex gap-1.5">
        <Button
          variant="ghost"
          size="sm"
          aria-label={`Rename ${item.name}`}
          onClick={() => {
            setName(item.name);
            setRow({ kind: 'rename', id: item.id });
          }}
        >
          Rename
        </Button>
        <Button
          variant="ghost"
          size="sm"
          aria-label={`Remove ${item.name}`}
          onClick={() => {
            setRow({ kind: 'remove', id: item.id });
          }}
        >
          Remove
        </Button>
      </div>
    </li>
  );
}
