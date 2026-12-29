import { newIdempotencyKey } from '@wrapt/api-client/query';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useId, useRef, useState, type ReactNode } from 'react';
import { notify } from '@/data/notify';
import { EYEBROW } from '../parts/Dsec';
import { usePeek } from '../peek/usePeek';
import {
  directoryPeekQuery,
  useMergeContacts,
  type DirectoryPeek,
  type MergeBody,
} from './directory-api';
import { mergeRefusal } from './merge-reasons';

type Sides = readonly [DirectoryPeek, DirectoryPeek];

const primaryEmail = (contact: DirectoryPeek): string | undefined =>
  contact.identifiers.find((i) => i.kind === 'email' && i.primary)?.value ?? undefined;

/** One question of the dialog: a radio per record; the answer is the record's key. */
function Choice({
  title,
  options,
  value,
  onChange,
  children,
}: {
  title: string;
  options: readonly { ref: string; label: ReactNode; detail: string }[];
  value: string;
  onChange: (ref: string) => void;
  children?: ReactNode;
}) {
  const id = useId();
  return (
    <div role="radiogroup" aria-labelledby={id} className="flex flex-col gap-2">
      <h3 id={id} className={`${EYEBROW} mb-px`}>
        {title}
      </h3>
      {options.map((o) => (
        <label key={o.ref} className="flex items-center gap-2 py-[3px] text-base">
          <input
            type="radio"
            name={id}
            checked={value === o.ref}
            onChange={() => {
              onChange(o.ref);
            }}
            className="size-[15px] flex-none accent-accent"
          />
          <span className="min-w-0 wrap-anywhere">
            {o.label} <span className="text-sm text-fg-3">{o.detail}</span>
          </span>
        </label>
      ))}
      {children}
    </div>
  );
}

/** The value of each record that has one the reader can see. Two of them are a choice. */
function values(
  sides: Sides,
  of: (contact: DirectoryPeek) => string | null | undefined,
): { ref: string; label: string; detail: string }[] {
  return sides.flatMap((s) => {
    const value = of(s);
    return value ? [{ ref: s.ref, label: value, detail: `from ${s.ref}` }] : [];
  });
}

/** The questions, once both records are read. The answers name a record, so they hold either way. */
function Questions({
  sides,
  survivor,
  onSurvivor,
  onClose,
}: {
  sides: Sides;
  survivor: string;
  onSurvivor: (ref: string) => void;
  onClose: () => void;
}) {
  const peek = usePeek();
  const [mine, other] = sides;
  const [name, setName] = useState(mine.ref);
  const [email, setEmail] = useState(mine.ref);
  const [problem, setProblem] = useState<string>();
  // The server keeps the survivor's name, also when it has none, unless it is told otherwise: the
  // only name is sent as the choice. Of a name the reader may not see, nothing is said.
  const names = sides.some((s) => s.name_hidden) ? [] : values(sides, (s) => s.name);
  const [onlyName] = names.length === 1 ? names : [];
  // The only address needs no choice: the server moves it and leaves it primary.
  const emails = values(sides, primaryEmail);
  const merge = useMergeContacts((done) => {
    onClose();
    notify({
      title: `${done.from_ref} was merged into ${done.into_ref}. You can undo for 90 days.`,
    });
    if (done.into_ref !== peek.ref) void peek.open(done.into_ref);
  });
  // One key per request as it reads: a retry of the same one replays instead of repeating it.
  const request = useRef({ text: '', key: '' });

  const send = () => {
    const side = (chosen: string) => (chosen === survivor ? 'into' : 'from');
    const person = mine.kind === 'person';
    const choices = {
      ...(names.length > 0
        ? { [person ? 'display_name' : 'name']: side(onlyName?.ref ?? name) }
        : {}),
      ...(emails.length > 1 ? { primary_email: side(email) } : {}),
    } as NonNullable<MergeBody['choices']>;
    const body: MergeBody = {
      from: survivor === mine.ref ? other.ref : mine.ref,
      ...(Object.keys(choices).length > 0 ? { choices } : {}),
    };
    const text = JSON.stringify([survivor, body]);
    if (request.current.text !== text) request.current = { text, key: newIdempotencyKey() };
    setProblem(undefined);
    merge.mutate(
      { into: survivor, body, key: request.current.key },
      {
        onError: (error) => {
          setProblem(mergeRefusal(error));
        },
      },
    );
  };

  return (
    <>
      <DialogBody>
        <Choice
          title="Record that survives"
          options={sides.map((s) => ({
            ref: s.ref,
            label: (
              <>
                <span className="font-mono">{s.ref}</span>
                {s.name ? ` ${s.name}` : ''}
              </>
            ),
            detail: s.known_to.map((k) => k.name).join(', '),
          }))}
          value={survivor}
          onChange={onSurvivor}
        />
        {names.length > 1 ? (
          <Choice title="Name" options={names} value={name} onChange={setName} />
        ) : null}
        {onlyName ? (
          <div className="flex flex-col gap-2">
            <h3 className={`${EYEBROW} mb-px`}>Name</h3>
            <p className="py-[3px] text-base wrap-anywhere">
              {onlyName.label} <span className="text-sm text-fg-3">{onlyName.detail}</span>
            </p>
          </div>
        ) : null}
        {emails.length > 1 ? (
          <Choice title="Primary email" options={emails} value={email} onChange={setEmail}>
            <p className="text-sm text-fg-3">
              The email you do not choose stays as another identifier.
            </p>
          </Choice>
        ) : null}
        <p className="text-md text-fg-3">Only admins can merge. You can undo for 90 days.</p>
        {problem ? (
          <p role="alert" className="text-sm text-bad-ink">
            {problem}
          </p>
        ) : null}
      </DialogBody>
      <DialogFooter>
        <Button type="button" onClick={onClose}>
          Cancel
        </Button>
        <Button type="button" variant="primary" disabled={merge.isPending} onClick={send}>
          Merge
        </Button>
      </DialogFooter>
    </>
  );
}

/**
 * Merge the open contact with a possible duplicate (the mockup's `dirmerge`): which record stays,
 * and whose name and primary address. The other record comes from its own read. Stays open with
 * the reason in words when the server refuses; afterwards the drawer shows the survivor.
 */
export function MergeContactsDialog({
  contact,
  otherRef,
  onClose,
}: {
  contact: DirectoryPeek;
  otherRef: string;
  onClose: () => void;
}) {
  const other = useQuery(directoryPeekQuery(otherRef));
  // The record as it was when the dialog opened: a live change must not move the choices.
  const [mine] = useState(contact);
  const [survivor, setSurvivor] = useState(mine.ref);
  const loser = survivor === mine.ref ? otherRef : mine.ref;
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>
            Merge <span className="font-mono text-sm">{loser}</span> into{' '}
            <span className="font-mono text-sm">{survivor}</span>?
          </DialogTitle>
        </DialogHeader>
        {other.data ? (
          <Questions
            sides={[mine, other.data]}
            survivor={survivor}
            onSurvivor={setSurvivor}
            onClose={onClose}
          />
        ) : (
          <DialogBody>
            {other.isError ? (
              <div role="alert" className="flex flex-col items-start gap-3">
                <p className="text-md">{`Could not load ${otherRef}.`}</p>
                <Button
                  size="sm"
                  onClick={() => {
                    void other.refetch();
                  }}
                >
                  Retry
                </Button>
              </div>
            ) : (
              <p className="text-md text-fg-2">Loading…</p>
            )}
          </DialogBody>
        )}
      </DialogContent>
    </Dialog>
  );
}
