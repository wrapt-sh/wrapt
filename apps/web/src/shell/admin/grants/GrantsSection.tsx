import { ApiError, newIdempotencyKey } from '@wrapt/api-client/query';
import type { AdminGrant, AdminUser } from '@wrapt/api-client/platform';
import {
  Avatar,
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  Pill,
  Textarea,
} from '@wrapt/ui';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Plus } from 'lucide-react';
import { useId, useState } from 'react';
import { notify } from '@/data/notify';
import { guardedMutationFn, useWriteState } from '@/data/write-guard';
import { StepUpPrompt, useStepUp, type StepUp } from '@/shell/auth/StepUp';
import { formatDate } from '@/shell/settings/format';
import { SectionFrame } from '@/shell/settings/SectionFrame';
import { useShellServices } from '@/shell/services';
import { EmptyState, ErrorState, LoadingState } from '@/shell/states/States';
import { WriteGate, WriteNote } from '@/shell/states/WriteGate';
import { writeErrorMessage } from '@/shell/states/write-error';
import { Note } from '../plugins/marketplace-ui';
import { grantsQuery, usersQuery } from '../queries';
import { createGrant, findGrant, revokeGrant, useGrantClasses, type GrantClass } from './grants';

const ROLE_LABEL: Record<AdminUser['role'], string> = {
  admin: 'Admin',
  member: 'Member',
  guest: 'Guest',
};

const STATUS_LABEL: Record<Exclude<AdminUser['status'], 'active'>, string> = {
  suspended: 'Suspended',
  deactivated: 'Deactivated',
};

/** What an open dialog is about: one person and one class. */
interface Target {
  kind: 'grant' | 'details';
  person: AdminUser;
  cls: GrantClass;
}

function PersonCell({ person, you }: { person: AdminUser; you: boolean }) {
  return (
    <div className="flex min-w-0 items-center gap-2">
      <Avatar name={person.display_name} seed={person.id} size="lg" />
      <span className="min-w-0">
        <span className="flex items-center gap-2">
          <span className="font-medium">{person.display_name}</span>
          {you && <span className="font-normal text-fg-3">(you)</span>}
          {person.status !== 'active' && <Pill>{STATUS_LABEL[person.status]}</Pill>}
        </span>
        <span className="block text-[12px] font-normal text-fg-3">{person.email}</span>
      </span>
    </div>
  );
}

/** Mockup `.ag-cell`: one 22px rounded control per person and class. */
const CELL =
  'inline-flex h-[22px] items-center gap-1.25 rounded-full px-2 text-[11.5px] font-medium hover:bg-hover hover:text-fg focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent/45 disabled:cursor-not-allowed disabled:opacity-50';
/** Mockup `.ag-cell.on`: the granted control is itself the chip, with a green dot. */
const CELL_GRANTED = `${CELL} bg-sunken text-fg shadow-[inset_0_0_0_1px_var(--line)]`;
const CELL_GRANT = `${CELL} text-fg-3`;

function GrantCell({
  person,
  cls,
  grant,
  disabled,
  onOpen,
}: {
  person: AdminUser;
  cls: GrantClass;
  grant: AdminGrant | undefined;
  disabled: boolean;
  onOpen: (target: Target) => void;
}) {
  if (grant) {
    return (
      <button
        type="button"
        className={CELL_GRANTED}
        aria-label={`${cls.label} for ${person.display_name}: granted. Details and revoke`}
        onClick={() => {
          onOpen({ kind: 'details', person, cls });
        }}
      >
        <span aria-hidden="true" className="size-1.5 rounded-full bg-good" />
        Granted
      </button>
    );
  }
  return (
    <button
      type="button"
      className={CELL_GRANT}
      disabled={disabled}
      aria-label={`Grant ${cls.label} to ${person.display_name}`}
      onClick={() => {
        onOpen({ kind: 'grant', person, cls });
      }}
    >
      <Icon icon={Plus} size={14} />
      Grant
    </button>
  );
}

/** The message under a dialog's buttons after a refused or failed write. */
function grantError(error: unknown, person: string, cls: string, action: string): string {
  if (error instanceof ApiError && error.kind === 'conflict') {
    return `${person} already has ${cls}.`;
  }
  return writeErrorMessage(error, action);
}

function GrantDialog({
  target,
  self,
  stepUp,
  onClose,
}: {
  target: Target;
  self: boolean;
  stepUp: StepUp;
  onClose: () => void;
}) {
  const { api } = useShellServices();
  const queryClient = useQueryClient();
  const reasonId = useId();
  const { person, cls } = target;
  const [reason, setReason] = useState('');
  const [message, setMessage] = useState<string | undefined>(undefined);
  const key = grantsQuery(api).queryKey;
  const grant = useMutation({
    mutationFn: guardedMutationFn((v: { reason: string; idempotencyKey: string }) =>
      createGrant(
        api,
        { user_id: person.id, data_class: cls.id, reason: v.reason },
        v.idempotencyKey,
      ),
    ),
    // The mutation's own callbacks, not mutate's: they run even when the dialog was closed
    // before the answer, so the table always reads the list again.
    onSuccess: () => {
      notify({ title: `${cls.label} granted to ${self ? 'you' : person.display_name}` });
    },
    onSettled: () => {
      void queryClient.invalidateQueries({ queryKey: key });
    },
  });
  const submit = () => {
    const text = reason.trim();
    if (text === '') {
      setMessage('Enter a reason.');
      return;
    }
    setMessage(undefined);
    grant.mutate(
      { reason: text, idempotencyKey: newIdempotencyKey() },
      {
        onSuccess: () => {
          stepUp.dismiss();
          onClose();
        },
        onError: (error) => {
          if (stepUp.handle(error)) {
            onClose();
            return;
          }
          setMessage(grantError(error, person.display_name, cls.label, `grant ${cls.label}`));
        },
      },
    );
  };
  const firstName = person.display_name.split(' ')[0] ?? person.display_name;
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{`Grant ${cls.label} to ${self ? 'yourself' : person.display_name}`}</DialogTitle>
          <DialogDescription>{cls.description}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          {self && (
            <div className="mb-3">
              <Note>
                Admins see a data class only through a grant, like everyone else. The grant is
                recorded in Audit under your name.
              </Note>
            </div>
          )}
          <div className="flex flex-col gap-1.5">
            <label htmlFor={reasonId} className="text-sm font-medium">
              Reason
            </label>
            <Textarea
              id={reasonId}
              rows={3}
              maxLength={1000}
              value={reason}
              placeholder={`${self ? 'Why you need it' : `Why ${firstName} needs it`}. Kept with the grant and in Audit.`}
              aria-invalid={message === 'Enter a reason.' || undefined}
              onChange={(event) => {
                setReason(event.target.value);
              }}
            />
          </div>
        </DialogBody>
        <DialogFooter>
          <div className="flex flex-1 flex-col items-end gap-1.5">
            <div className="flex gap-2">
              <Button onClick={onClose}>Cancel</Button>
              <WriteGate>
                {(disabled) => (
                  <Button variant="primary" disabled={disabled || grant.isPending} onClick={submit}>
                    Grant
                  </Button>
                )}
              </WriteGate>
            </div>
            {message !== undefined && (
              <p role="alert" className="text-[12px] text-bad-ink">
                {message}
              </p>
            )}
          </div>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function DetailsDialog({
  target,
  grant,
  self,
  stepUp,
  onClose,
}: {
  target: Target;
  grant: AdminGrant;
  self: boolean;
  stepUp: StepUp;
  onClose: () => void;
}) {
  const { api } = useShellServices();
  const queryClient = useQueryClient();
  const { person, cls } = target;
  const [message, setMessage] = useState<string | undefined>(undefined);
  const key = grantsQuery(api).queryKey;
  const revoke = useMutation({
    mutationFn: guardedMutationFn((v: { idempotencyKey: string }) =>
      revokeGrant(api, grant.id, v.idempotencyKey),
    ),
    // As in the grant dialog: these run even when the dialog was closed before the answer.
    onSuccess: () => {
      notify({ title: `${cls.label} revoked from ${self ? 'you' : person.display_name}` });
    },
    onSettled: () => {
      void queryClient.invalidateQueries({ queryKey: key });
    },
  });
  const submit = () => {
    setMessage(undefined);
    revoke.mutate(
      { idempotencyKey: newIdempotencyKey() },
      {
        onSuccess: () => {
          stepUp.dismiss();
          onClose();
        },
        onError: (error) => {
          if (stepUp.handle(error)) {
            onClose();
            return;
          }
          setMessage(writeErrorMessage(error, `revoke ${cls.label}`));
        },
      },
    );
  };
  const firstName = person.display_name.split(' ')[0] ?? person.display_name;
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{`${cls.label} for ${self ? 'you' : person.display_name}`}</DialogTitle>
        </DialogHeader>
        <DialogBody>
          <dl className="grid grid-cols-[max-content_minmax(0,1fr)] gap-x-4 gap-y-1.5 text-md">
            <dt className="text-fg-3">Granted by</dt>
            <dd>
              <span>{grant.granted_by.name}</span> · <span>{formatDate(grant.granted_at)}</span>
            </dd>
            <dt className="text-fg-3">Reason</dt>
            <dd>{grant.reason}</dd>
            <dt className="text-fg-3">Expires</dt>
            <dd>{formatDate(grant.expires_at)}</dd>
          </dl>
          <div className="mt-3">
            <Note>
              {`Revoking hides ${cls.label.toLowerCase()} data from ${self ? 'you' : firstName} at once. You can grant it again later.`}
            </Note>
          </div>
        </DialogBody>
        <DialogFooter>
          <div className="flex flex-1 flex-col items-end gap-1.5">
            <div className="flex gap-2">
              <Button onClick={onClose}>Close</Button>
              <WriteGate>
                {(disabled) => (
                  <Button
                    variant="primary"
                    disabled={disabled || revoke.isPending}
                    onClick={submit}
                  >
                    Revoke
                  </Button>
                )}
              </WriteGate>
            </div>
            {message !== undefined && (
              <p role="alert" className="text-[12px] text-bad-ink">
                {message}
              </p>
            )}
          </div>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/**
 * Admin > Grants (mockup `admin-grants.js`, ADR-0009): each person with the data classes granted
 * to them. An admin grants or revokes one class for one person, themselves included; every change
 * needs a recent sign-in (`step_up_required` shows the shared prompt) and is recorded in Audit by
 * the server. Not optimistic: a cell changes when the list is read again.
 */
export function GrantsSection() {
  const { api, user } = useShellServices();
  const users = useQuery(usersQuery(api));
  const grants = useQuery(grantsQuery(api));
  const stepUp = useStepUp();
  const write = useWriteState();
  const [target, setTarget] = useState<Target | undefined>(undefined);
  const people = users.data?.items ?? [];
  const list = grants.data?.items ?? [];
  const classes = useGrantClasses(list);
  const failed = users.isError || grants.isError;
  const loading = !failed && (users.isPending || grants.isPending);
  const close = () => {
    setTarget(undefined);
  };
  const open = target
    ? { target, grant: findGrant(list, target.person.id, target.cls.id) }
    : undefined;
  return (
    <SectionFrame
      title="Grants"
      lead="A data class keeps sensitive data hidden until an admin grants it to a person, admins included. Granting and revoking need a sign-in from the last 15 minutes."
    >
      <WriteNote />
      {stepUp.required && <StepUpPrompt onDismiss={stepUp.dismiss} />}
      {loading && <LoadingState label="Loading grants" />}
      {failed && (
        <ErrorState
          title="Couldn't load grants"
          onRetry={() => {
            void users.refetch();
            void grants.refetch();
          }}
        />
      )}
      {users.data && grants.data && people.length === 0 && (
        <EmptyState title="No people">People appear here once they have an account.</EmptyState>
      )}
      {users.data && grants.data && people.length > 0 && (
        <>
          <p className="text-sm text-fg-3">
            {`${String(people.length)} ${people.length === 1 ? 'person' : 'people'} · ${String(list.length)} ${list.length === 1 ? 'grant' : 'grants'} · each change is recorded in Audit`}
          </p>
          <div className="overflow-x-auto">
            <table className="w-full min-w-[56rem] border-collapse text-left text-md">
              <caption className="sr-only">Data class grants</caption>
              <thead>
                <tr className="border-b border-line text-sm text-fg-2">
                  <th scope="col" className="py-2 pr-4 font-medium">
                    Person
                  </th>
                  <th scope="col" className="py-2 pr-4 font-medium">
                    Role
                  </th>
                  {classes.map((cls) => (
                    <th
                      key={cls.id}
                      scope="col"
                      title={cls.description}
                      className="py-2 pr-4 font-medium whitespace-nowrap"
                    >
                      {cls.label}{' '}
                      <span className="font-normal text-fg-3 tabular-nums">
                        {list.filter((g) => g.data_class === cls.id).length}
                      </span>
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {people.map((person) => (
                  <tr key={person.id} className="border-b border-line align-middle">
                    <th scope="row" className="py-2 pr-4 text-left font-normal">
                      <PersonCell person={person} you={person.id === user.id} />
                    </th>
                    <td className="py-2 pr-4">
                      <Pill>{ROLE_LABEL[person.role]}</Pill>
                    </td>
                    {classes.map((cls) => (
                      <td key={cls.id} className="py-2 pr-4 whitespace-nowrap">
                        <GrantCell
                          person={person}
                          cls={cls}
                          grant={findGrant(list, person.id, cls.id)}
                          disabled={write.disabled}
                          onOpen={setTarget}
                        />
                      </td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          <dl className="grid grid-cols-[max-content_minmax(0,1fr)] gap-x-3.5 gap-y-1 text-[12px]">
            {classes.map((cls) => (
              <div key={cls.id} className="contents">
                <dt className="font-medium text-fg-2">{cls.label}</dt>
                <dd className="text-fg-3">{cls.description}</dd>
              </div>
            ))}
          </dl>
        </>
      )}
      {open?.target.kind === 'grant' && (
        <GrantDialog
          key={`${open.target.person.id}:${open.target.cls.id}`}
          target={open.target}
          self={open.target.person.id === user.id}
          stepUp={stepUp}
          onClose={close}
        />
      )}
      {open?.target.kind === 'details' && open.grant && (
        <DetailsDialog
          key={`${open.target.person.id}:${open.target.cls.id}`}
          target={open.target}
          grant={open.grant}
          self={open.target.person.id === user.id}
          stepUp={stepUp}
          onClose={close}
        />
      )}
    </SectionFrame>
  );
}
