import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
} from '@wrapt/ui';
import { newIdempotencyKey } from '@wrapt/api-client/query';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { Link2, Lock, X } from 'lucide-react';
import { Suspense, useState, type ReactNode } from 'react';
import {
  guardedMutationFn,
  PeoplePicker,
  PersonAvatar,
  PersonName,
  useCurrentUser,
  usePerson,
  useWriteState,
} from '@/shell/sdk';
import { DEPENDENT_OPTIONS, useNoteDependents } from '../dependents';
import { errorDetail } from '../errors';
import { invalidateNotes } from '../invalidation';
import { addShare, removeShare, setShareRole, sharesQuery } from '../requests';
import { isShareRole, peopleCount, ROLE_LABEL, SHARE_ROLES } from '../sharing';
import { useTreeUi } from '../tree-state';
import type { Note, NoteShare, NoteShares, ShareRole, Space } from '../types';
import { copyPageLink } from './copy-link';

const SELECT =
  'h-control w-[118px] shrink-0 rounded-md border border-line-control bg-surface px-2 text-md text-fg disabled:opacity-50 max-md:h-11';
const ROW = 'flex min-h-10 items-center gap-2.5 text-md max-md:min-h-12';

function RoleSelect({
  label,
  value,
  disabled,
  className = '',
  onChange,
}: {
  label: string;
  value: ShareRole;
  disabled: boolean;
  className?: string;
  onChange: (role: ShareRole) => void;
}) {
  return (
    <select
      aria-label={label}
      value={value}
      disabled={disabled}
      className={`${SELECT} ${className}`}
      onChange={(event) => {
        if (isShareRole(event.target.value)) onChange(event.target.value);
      }}
    >
      {SHARE_ROLES.map((role) => (
        <option key={role} value={role}>
          {ROLE_LABEL[role]}
        </option>
      ))}
    </select>
  );
}

/** What stands where a role cannot be changed here, in the column of the roles. */
const Fixed = ({ children }: { children?: ReactNode }) => (
  <span className="mr-8 w-[118px] shrink-0 pl-2.5 text-sm text-fg-3 max-md:mr-[46px]">
    {children}
  </span>
);

const Tile = ({ children }: { children: ReactNode }) => (
  <span
    aria-hidden="true"
    className="inline-grid size-7 shrink-0 place-items-center rounded-[7px] bg-line text-md font-semibold text-fg-2"
  >
    {children}
  </span>
);

function Name({ userId }: { userId: string }) {
  const me = useCurrentUser().id === userId;
  return (
    <>
      <PersonName userId={userId} />
      {me && <span className="text-fg-3"> (you)</span>}
    </>
  );
}

/** Who has the page without any share: the owner of a private page, or its teamspace's people. */
function BaseRow({
  note,
  space,
  ownerId,
}: {
  note: Note;
  space: Space | undefined;
  ownerId: string | null;
}) {
  if (ownerId !== null) {
    return (
      <li className={ROW}>
        <PersonAvatar userId={ownerId} size="lg" />
        <span className="min-w-0 flex-1 truncate">
          <Name userId={ownerId} />
        </span>
        <Fixed>Owner</Fixed>
      </li>
    );
  }
  const name = note.space.name ?? null;
  if (note.space.kind === 'workspace') {
    return (
      <li className={ROW}>
        <Tile>{name?.slice(0, 1) ?? ''}</Tile>
        <span className="min-w-0 flex-1 truncate">Everyone in the project</span>
        <Fixed>{space && ROLE_LABEL[space.default_role]}</Fixed>
      </li>
    );
  }
  // Without a role in the teamspace the server tells neither its name nor how many people are in it.
  return (
    <li className={ROW}>
      <Tile>{name === null ? <Icon icon={Lock} size={14} /> : name.slice(0, 1)}</Tile>
      <span className="min-w-0 flex-1 truncate">
        {name === null ? 'Members of its teamspace' : `Members of ${name}`}
      </span>
      <Fixed>{typeof space?.member_count === 'number' && peopleCount(space.member_count)}</Fixed>
    </li>
  );
}

function ShareRow({
  share,
  canManage,
  busy,
  onRole,
  onRemove,
  onThrough,
}: {
  share: NoteShare;
  canManage: boolean;
  busy: boolean;
  onRole: (role: ShareRole) => void;
  onRemove: () => void;
  onThrough: (key: string) => void;
}) {
  const { person } = usePerson(share.user_id);
  const name = person?.display_name ?? 'this person';
  const { from } = share;
  return (
    <li className={ROW} data-slot="note-share">
      <PersonAvatar userId={share.user_id} size="lg" />
      <span className="flex min-w-0 flex-1 flex-wrap items-baseline gap-x-1.5">
        <span className="min-w-0 truncate">
          <Name userId={share.user_id} />
        </span>
        {share.inherited &&
          (from ? (
            <button
              type="button"
              className="min-w-0 truncate rounded-sm text-sm text-fg-3 hover:text-fg hover:underline focus-visible:outline-2 focus-visible:outline-accent"
              onClick={() => {
                onThrough(from.key);
              }}
            >
              Through {from.title}
            </button>
          ) : (
            <span className="text-sm text-fg-3">Through a page above</span>
          ))}
      </span>
      {canManage && !share.inherited ? (
        <>
          <RoleSelect
            label={`Role of ${name}`}
            value={share.role}
            disabled={busy}
            onChange={onRole}
          />
          <Button
            variant="ghost"
            size="icon-sm"
            className="w-6 min-w-0 max-md:w-9"
            aria-label={`Remove ${name}`}
            title="Remove"
            disabled={busy}
            onClick={onRemove}
          >
            <Icon icon={X} size={14} />
          </Button>
        </>
      ) : (
        <Fixed>{ROLE_LABEL[share.role]}</Fixed>
      )}
    </li>
  );
}

/** The dialog's first line: what adding a person gives here, agents included, or who may add one. */
function Hint({ note, shares }: { note: Note; shares: NoteShares }) {
  const owner = shares.private_owner_id;
  if (!shares.can_manage) {
    return owner === null ? (
      'Only people who manage its teamspace can change who has access.'
    ) : (
      <>
        Only <PersonName userId={owner} /> can change who has access.
      </>
    );
  }
  if (owner !== null)
    return 'People you add can open this page and its sub-pages, and their agents can read them too.';
  if (note.space.kind === 'restricted')
    return `People you add can open this page and its sub-pages, also when they are not in ${note.space.name ?? 'its teamspace'}. Their agents can read them too.`;
  return 'Everyone in the project can already open this page. Add a person to give them another role here.';
}

/**
 * The Share dialog (NTS-FR-91; mockup `MODALS.noteShare`): one page with people of its project, as
 * Viewer, Commenter or Editor. A share only adds access, so what people have through the space is a
 * fact at the top of the list. Whoever cannot change it sees the same list, read-only. The server
 * leaves out what the reader may not know: the teamspace's name and the titles of the pages above.
 */
export default function ShareDialog({
  note,
  space,
  onClose,
}: {
  note: Note;
  /** The page's space, when the person has a role in it. */
  space: Space | undefined;
  onClose: () => void;
}) {
  // The list is read again whenever the page is: a share changes the page, also from elsewhere.
  const live = useNoteDependents(note.key);
  const shares = useQuery({ ...sharesQuery(note.key), ...DEPENDENT_OPTIONS, enabled: live });
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent className="max-w-[520px]">
        <DialogHeader>
          <DialogTitle>Share “{note.title}”</DialogTitle>
          <DialogDescription>
            {shares.data ? <Hint note={note} shares={shares.data} /> : 'Who can open this page.'}
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          {shares.data ? (
            <Sharing note={note} space={space} shares={shares.data} onClose={onClose} />
          ) : shares.isError ? (
            <p role="alert" className="flex items-center gap-2 text-md text-bad-ink">
              Could not load who has access.
              <Button size="sm" onClick={() => void shares.refetch()}>
                Retry
              </Button>
            </p>
          ) : (
            <p role="status" className="text-md text-fg-3">
              Loading…
            </p>
          )}
        </DialogBody>
        <DialogFooter>
          <Button
            variant="ghost"
            onClick={() => {
              copyPageLink(note.key);
            }}
          >
            <Icon icon={Link2} size={14} />
            Copy link
          </Button>
          <Button onClick={onClose}>Done</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function Sharing({
  note,
  space,
  shares,
  onClose,
}: {
  note: Note;
  space: Space | undefined;
  shares: NoteShares;
  onClose: () => void;
}) {
  const me = useCurrentUser().id;
  const navigate = useNavigate();
  const { update } = useTreeUi();
  const writeState = useWriteState();
  const [person, setPerson] = useState<string | null>(null);
  const [role, setRole] = useState<ShareRole>('viewer');
  const [error, setError] = useState<string | null>(null);

  const settle = {
    onMutate: () => {
      setError(null);
    },
    // The page's role and count, Shared and Private, and this list.
    onSuccess: () => void invalidateNotes(),
  };
  const failed = (fallback: string) => (failure: unknown) => {
    setError(errorDetail(failure, fallback));
  };
  const add = useMutation({
    mutationFn: guardedMutationFn((vars: { user_id: string; role: ShareRole }) =>
      addShare(note.key, vars, newIdempotencyKey()),
    ),
    ...settle,
    onSuccess: () => {
      setPerson(null);
      settle.onSuccess();
    },
    onError: failed('Could not share the page.'),
  });
  const change = useMutation({
    mutationFn: guardedMutationFn((vars: { user_id: string; role: ShareRole }) =>
      setShareRole(note.key, vars.user_id, vars.role, newIdempotencyKey()),
    ),
    ...settle,
    onError: failed('Could not change the role.'),
  });
  const remove = useMutation({
    mutationFn: guardedMutationFn((userId: string) =>
      removeShare(note.key, userId, newIdempotencyKey()),
    ),
    ...settle,
    onError: failed('Could not remove the person.'),
  });
  const busy = add.isPending || change.isPending || remove.isPending || writeState.disabled;

  const pick = (userId: string | null): void => {
    setError(null);
    const here = shares.items.some((share) => share.user_id === userId && !share.inherited);
    if (userId === me || userId === shares.private_owner_id || here) {
      setPerson(null);
      setError(userId === me ? 'You already have this page.' : 'This person already has the page.');
    } else setPerson(userId);
  };

  return (
    <>
      {shares.can_manage && (
        <form
          aria-label="Add a person"
          className="flex items-center gap-2 max-md:flex-wrap"
          onSubmit={(event) => {
            event.preventDefault();
            if (person !== null) add.mutate({ user_id: person, role });
          }}
        >
          <Suspense fallback={<span className="h-control flex-1 max-md:h-11 max-md:basis-full" />}>
            <PeoplePicker
              label="Person"
              placeholder="Add a person…"
              className="flex min-w-0 flex-1 flex-nowrap max-md:basis-full [&>button]:max-w-none [&>button]:flex-1 max-md:[&>button]:h-11"
              value={person}
              disabled={busy}
              onChange={pick}
            />
          </Suspense>
          <RoleSelect
            label="Role"
            value={role}
            disabled={busy}
            className="max-md:flex-1"
            onChange={setRole}
          />
          <Button type="submit" variant="primary" disabled={person === null || busy}>
            Share
          </Button>
        </form>
      )}
      {writeState.label && <p className="text-sm text-fg-2">{writeState.label}</p>}
      {error !== null && (
        <p role="alert" className="text-sm text-bad-ink">
          {error}
        </p>
      )}
      <section aria-labelledby="note-share-people">
        <h3 id="note-share-people" className="mb-1 text-sm font-medium text-fg-2">
          People with access
        </h3>
        <ul
          aria-labelledby="note-share-people"
          className="m-0 flex max-h-[50dvh] list-none flex-col overflow-y-auto p-0"
        >
          <BaseRow note={note} space={space} ownerId={shares.private_owner_id} />
          {shares.items.map((share, index) => (
            <ShareRow
              key={`${share.user_id}:${share.inherited ? String(index) : 'here'}`}
              share={share}
              canManage={shares.can_manage}
              busy={busy}
              onRole={(next) => {
                change.mutate({ user_id: share.user_id, role: next });
              }}
              onRemove={() => {
                remove.mutate(share.user_id);
              }}
              onThrough={(key) => {
                // It is changed on that page, so its dialog opens there.
                update((previous) => ({ ...previous, shareKey: key }));
                onClose();
                void navigate({ to: '/notes/$key', params: { key } });
              }}
            />
          ))}
        </ul>
      </section>
    </>
  );
}
