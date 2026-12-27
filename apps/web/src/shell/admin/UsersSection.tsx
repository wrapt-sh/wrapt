import { ApiError, newIdempotencyKey } from '@wrapt/api-client/query';
import type { AdminUser, Page, Role } from '@wrapt/api-client/platform';
import {
  Avatar,
  Button,
  Icon,
  Pill,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from '@wrapt/ui';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Plus } from 'lucide-react';
import { useState } from 'react';
import { guardedMutationFn, useWriteState } from '@/data/write-guard';
import { StepUpPrompt, isStepUpRequired, useStepUp, type StepUp } from '@/shell/auth/StepUp';
import { formatDate } from '@/shell/settings/format';
import { SectionFrame } from '@/shell/settings/SectionFrame';
import { useShellServices } from '@/shell/services';
import { EmptyState, ErrorState, LoadingState } from '@/shell/states/States';
import { WriteNote } from '@/shell/states/WriteGate';
import { writeErrorMessage } from '@/shell/states/write-error';
import { InviteDialog } from './invites/InviteDialog';
import { OnboardingCell } from './invites/OnboardingCell';
import { RowActions } from './invites/RowActions';
import { buildRows, type UserRow } from './invites/rows';
import { invitesQuery, usersQuery } from './queries';
import { ResetLinkAction } from './ResetLinkAction';

const ROLES: readonly { value: Role; label: string }[] = [
  { value: 'admin', label: 'Admin' },
  { value: 'member', label: 'Member' },
  { value: 'guest', label: 'Guest' },
];

/** The pill beside the name of a person who is not active; an active person has none. */
const STATUS_LABEL: Record<Exclude<AdminUser['status'], 'active'>, string> = {
  suspended: 'Suspended',
  deactivated: 'Deactivated',
};

/** The message under a role select after a failed change; the last admin is a 409 `conflict`. */
export function roleErrorMessage(error: unknown): string {
  if (error instanceof ApiError && error.kind === 'conflict') {
    return "You can't remove the last admin. Make someone else an admin first.";
  }
  return writeErrorMessage(error, 'change the role');
}

function RoleSelect({ user, stepUp }: { user: AdminUser; stepUp: StepUp }) {
  const { api } = useShellServices();
  const queryClient = useQueryClient();
  const write = useWriteState();
  const change = useMutation({
    mutationFn: guardedMutationFn((v: { role: Role; idempotencyKey: string }) =>
      api.setUserRole(user.id, v.role, { idempotencyKey: v.idempotencyKey }),
    ),
  });
  const select = (
    <Select
      items={ROLES}
      value={user.role}
      disabled={write.disabled || change.isPending}
      onValueChange={(role) => {
        if (role === null || role === user.role) return;
        change.mutate(
          { role, idempotencyKey: newIdempotencyKey() },
          {
            onSuccess: (updated) => {
              // Not optimistic: the row takes the server's answer, then the list is read again.
              const key = usersQuery(api).queryKey;
              queryClient.setQueryData<Page<AdminUser>>(key, (old) =>
                old
                  ? {
                      ...old,
                      items: old.items.map((u) => (u.id === updated.id ? { ...u, ...updated } : u)),
                    }
                  : old,
              );
              void queryClient.invalidateQueries({ queryKey: key });
              stepUp.dismiss();
            },
            onError: (error) => {
              stepUp.handle(error);
            },
          },
        );
      }}
    >
      <SelectTrigger
        aria-label={`Role of ${user.display_name}`}
        aria-busy={change.isPending || undefined}
        className="w-32"
      >
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {ROLES.map((role) => (
          <SelectItem key={role.value} value={role.value}>
            {role.label}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
  return (
    <div className="flex flex-col gap-1">
      <div className="flex items-center gap-2">
        {write.disabled ? (
          <Tooltip>
            {/* eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- the focus target of a disabled control's tooltip */}
            <TooltipTrigger render={<span tabIndex={0} className="inline-flex" />}>
              {select}
            </TooltipTrigger>
            <TooltipContent>{write.label}</TooltipContent>
          </Tooltip>
        ) : (
          select
        )}
        {change.isPending && <span className="text-sm text-fg-2">Saving…</span>}
      </div>
      {change.isError && !isStepUpRequired(change.error) && (
        <p role="alert" className="text-sm text-bad-ink">
          {roleErrorMessage(change.error)}
        </p>
      )}
    </div>
  );
}

function PersonCell({ row }: { row: UserRow }) {
  const name = row.kind === 'user' ? row.user.display_name : inviteName(row.invite.email);
  const email = row.kind === 'user' ? row.user.email : row.invite.email;
  const seed = row.kind === 'user' ? row.user.id : row.invite.id;
  const status = row.kind === 'user' ? row.user.status : 'active';
  return (
    <div className="flex min-w-0 items-center gap-2">
      <Avatar name={name} seed={seed} size="lg" />
      <span className="min-w-0">
        <span className="flex items-center gap-2">
          <span className="font-medium">{name}</span>
          {status !== 'active' && <Pill>{STATUS_LABEL[status]}</Pill>}
        </span>
        <span className="block text-[12px] font-normal text-fg-3">{email}</span>
      </span>
    </div>
  );
}

/** The name an invited address is shown under, as the mockup builds it: `lena.brandt@` is Lena Brandt. */
function inviteName(email: string): string {
  const name = (email.split('@')[0] ?? '')
    .split(/[._-]+/)
    .filter(Boolean)
    .map((word) => word.charAt(0).toUpperCase() + word.slice(1))
    .join(' ');
  return name === '' ? email : name;
}

const ROLE_LABEL: Record<Role, string> = { admin: 'Admin', member: 'Member', guest: 'Guest' };

/**
 * SHL-FR-90 and ADR-0109: the people and the open invites, with a role select per person and the
 * onboarding state of each. A role change is not optimistic: the select shows it is saving, the
 * row takes the server's answer, a failure leaves the row as it was and says why, and
 * `step_up_required` shows the shared prompt (plan D18). Invite people opens the dialog; an
 * invite row can get a new link or be revoked.
 */
export function UsersSection() {
  const { api } = useShellServices();
  const query = useQuery(usersQuery(api));
  const invites = useQuery(invitesQuery(api));
  const stepUp = useStepUp();
  const write = useWriteState();
  const [inviting, setInviting] = useState(false);
  const rows = buildRows(query.data?.items ?? [], invites.data?.items ?? []);
  const open = rows.filter((row) => row.kind === 'invite').length;
  return (
    <SectionFrame
      title="Users"
      lead="Everyone who can sign in, with their role. Role changes need a sign-in from the last 15 minutes."
      actions={
        <Button
          variant="primary"
          disabled={write.disabled}
          onClick={() => {
            setInviting(true);
          }}
        >
          <Icon icon={Plus} size={14} />
          Invite people
        </Button>
      }
    >
      <WriteNote />
      {stepUp.required && <StepUpPrompt onDismiss={stepUp.dismiss} />}
      {query.isPending && <LoadingState label="Loading users" />}
      {query.isError && (
        <ErrorState
          title="Couldn't load users"
          onRetry={() => {
            void query.refetch();
          }}
        />
      )}
      {invites.isError && (
        <p role="alert" className="text-sm text-bad-ink">
          Couldn&apos;t load the open invites.{' '}
          <button
            type="button"
            className="underline"
            onClick={() => {
              void invites.refetch();
            }}
          >
            Try again
          </button>
        </p>
      )}
      {query.data && rows.length === 0 && (
        <EmptyState title="No users">Users appear here after they sign in with Google.</EmptyState>
      )}
      {rows.length > 0 && (
        <>
          <p className="text-sm text-fg-3">
            {rows.length} {rows.length === 1 ? 'person' : 'people'}
            {open > 0 && ` · ${String(open)} ${open === 1 ? 'invite' : 'invites'} open`}
          </p>
          <div className="overflow-x-auto">
            <table className="w-full min-w-[44rem] border-collapse text-left text-md">
              <caption className="sr-only">Users</caption>
              <thead>
                <tr className="border-b border-line text-sm text-fg-2">
                  <th scope="col" className="py-2 pr-4 font-medium">
                    Person
                  </th>
                  <th scope="col" className="py-2 pr-4 font-medium">
                    Role
                  </th>
                  <th scope="col" className="py-2 pr-4 font-medium">
                    Last active
                  </th>
                  <th scope="col" className="py-2 pr-4 font-medium">
                    Onboarding
                  </th>
                  <th scope="col" className="py-2 text-right font-medium">
                    <span className="sr-only">Actions</span>
                  </th>
                </tr>
              </thead>
              <tbody>
                {rows.map((row) => (
                  <tr key={row.key} className="border-b border-line align-middle">
                    <th scope="row" className="py-2 pr-4 text-left font-normal">
                      <PersonCell row={row} />
                    </th>
                    <td className="py-2 pr-4">
                      {row.kind === 'user' ? (
                        <RoleSelect user={row.user} stepUp={stepUp} />
                      ) : (
                        <Pill>{ROLE_LABEL[row.invite.role]}</Pill>
                      )}
                    </td>
                    <td className="py-2 pr-4">
                      {row.kind === 'user' && row.user.last_login_at ? (
                        formatDate(row.user.last_login_at)
                      ) : (
                        <span className="text-fg-3">
                          {row.kind === 'invite' ? 'Not signed in yet' : 'Never'}
                        </span>
                      )}
                    </td>
                    <td className="py-2 pr-4">
                      <OnboardingCell row={row} />
                    </td>
                    <td className="py-2 text-right">
                      {row.kind === 'invite' ? (
                        <RowActions invite={row.invite} stepUp={stepUp} />
                      ) : (
                        <ResetLinkAction user={row.user} stepUp={stepUp} />
                      )}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </>
      )}
      <InviteDialog
        open={inviting}
        onOpenChange={setInviting}
        emailEnabled={invites.data?.email_enabled}
      />
    </SectionFrame>
  );
}
