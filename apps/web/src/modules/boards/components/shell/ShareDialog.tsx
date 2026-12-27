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
  SegmentedControl,
} from '@wrapt/ui';
import { newIdempotencyKey } from '@wrapt/api-client/query';
import { useMutation, useQuery } from '@tanstack/react-query';
import { Link2, X } from 'lucide-react';
import { Suspense } from 'react';
import {
  guardedMutationFn,
  notify,
  PeoplePicker,
  PersonAvatar,
  PersonName,
  useCurrentUser,
  useOptimisticPatch,
  usePerson,
} from '@/shell/sdk';
import { invalidateBoardAux } from '../../invalidation';
import { errorDetail } from '../../errors';
import { addMember, membersQuery, patchBoard, removeMember, setMemberRole } from '../../requests';
import type { BoardMember, BoardRecord, BoardRole, BoardVisibility } from '../../types';

/** The roles a person can be given (the owner is the board's creator and does not change). */
export const SHARE_ROLES: readonly { value: Exclude<BoardRole, 'owner'>; label: string }[] = [
  { value: 'viewer', label: 'Can view' },
  { value: 'commenter', label: 'Can comment' },
  { value: 'editor', label: 'Can edit' },
];

const VISIBILITY: readonly { value: BoardVisibility; label: string }[] = [
  { value: 'org', label: 'Workspace' },
  { value: 'restricted', label: 'Restricted' },
];

/** The link to a board: what Copy link puts on the clipboard. */
export function boardLink(key: string): string {
  return `${window.location.origin}/boards/${key}`;
}

const isShareRole = (value: string): value is Exclude<BoardRole, 'owner'> =>
  SHARE_ROLES.some((role) => role.value === value);

function MemberRow({
  member,
  isOwnerRow,
  canEdit,
  busy,
  onRole,
  onRemove,
}: {
  member: BoardMember;
  isOwnerRow: boolean;
  canEdit: boolean;
  busy: boolean;
  onRole: (role: Exclude<BoardRole, 'owner'>) => void;
  onRemove: () => void;
}) {
  const { person } = usePerson(member.principal);
  const name = person?.display_name ?? 'this person';
  const me = useCurrentUser().id === member.principal;
  return (
    <li data-slot="share-member" className="flex items-center gap-2.5 py-1.5">
      <PersonAvatar userId={member.principal} size="lg" />
      <span className="min-w-0 flex-1 truncate text-md">
        <PersonName userId={member.principal} />
        {me && <span className="text-fg-3"> (you)</span>}
      </span>
      {isOwnerRow ? (
        <span className="text-sm text-fg-3">Owner</span>
      ) : canEdit ? (
        <>
          <select
            aria-label={`Role of ${name}`}
            value={member.role}
            disabled={busy}
            onChange={(event) => {
              if (isShareRole(event.target.value)) onRole(event.target.value);
            }}
            className="h-control rounded-md border border-line-control bg-surface px-2 text-md text-fg"
          >
            {SHARE_ROLES.map((role) => (
              <option key={role.value} value={role.value}>
                {role.label}
              </option>
            ))}
          </select>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={`Remove ${name}`}
            title="Remove"
            disabled={busy}
            onClick={onRemove}
          >
            <Icon icon={X} />
          </Button>
        </>
      ) : (
        <span className="text-sm text-fg-3">
          {SHARE_ROLES.find((role) => role.value === member.role)?.label ?? member.role}
        </span>
      )}
    </li>
  );
}

/**
 * The sharing dialog (BD3 T6): who can open the board and what they can do. The owner sets the
 * visibility (the workspace or restricted to the people listed), the workspace's role, and adds,
 * changes and removes people; everyone else sees the same facts and can copy the link. Names come
 * from the shell's people directory, never ids.
 */
export function ShareDialog({ board, onClose }: { board: BoardRecord; onClose: () => void }) {
  const owner = board.my_role === 'owner';
  const members = useQuery(membersQuery(board.key));
  const patch = useOptimisticPatch<BoardRecord>(board.key, {
    module: 'boards',
    collection: 'boards',
    patch: (body, context) => patchBoard(board.key, body, context.idempotencyKey, context.ifMatch),
  });
  const refresh = (): void => {
    // PF-08: members, folders and versions; never the templates or the shortcuts.
    invalidateBoardAux();
  };
  const failed = (title: string) => (error: unknown) => {
    notify({ title, description: errorDetail(error, 'Try again.') });
  };

  const add = useMutation({
    mutationFn: guardedMutationFn(
      (vars: { principal: string; role: Exclude<BoardRole, 'owner'> }) =>
        addMember(board.key, vars, newIdempotencyKey()),
    ),
    onSuccess: refresh,
    onError: failed('Could not add the person'),
  });
  const change = useMutation({
    mutationFn: guardedMutationFn(
      (vars: { principal: string; role: Exclude<BoardRole, 'owner'> }) =>
        setMemberRole(board.key, vars.principal, vars.role, newIdempotencyKey()),
    ),
    onSuccess: refresh,
    onError: failed('Could not change the role'),
  });
  const remove = useMutation({
    mutationFn: guardedMutationFn((principal: string) =>
      removeMember(board.key, principal, newIdempotencyKey()),
    ),
    onSuccess: refresh,
    onError: failed('Could not remove the person'),
  });
  const busy = add.isPending || change.isPending || remove.isPending;

  const rows = members.data?.items ?? [];
  const restricted = board.visibility === 'restricted';
  const copy = async (): Promise<void> => {
    const link = boardLink(board.key);
    try {
      await navigator.clipboard.writeText(link);
      notify({ title: 'Link copied', description: link });
    } catch {
      notify({ title: 'Could not copy the link', description: link });
    }
  };
  const pick = (principal: string | null): void => {
    if (principal === null) return;
    if (principal === board.owner_id || rows.some((row) => row.principal === principal)) {
      notify({ title: 'That person already has access' });
      return;
    }
    add.mutate({ principal, role: 'editor' });
  };

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Share “{board.title}”</DialogTitle>
          <DialogDescription>
            {owner
              ? 'Choose who can open this board and what they can do.'
              : 'Only the owner can change who has access.'}
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          <section aria-labelledby="share-access" className="flex flex-col gap-2">
            <h3 id="share-access" className="text-sm font-medium text-fg-2">
              General access
            </h3>
            <div className="flex flex-wrap items-center gap-2.5">
              <SegmentedControl
                label="Who can open"
                options={VISIBILITY.map((option) => ({ ...option, disabled: !owner }))}
                value={board.visibility}
                onValueChange={(visibility) => {
                  if (visibility !== board.visibility) patch.mutate({ visibility });
                }}
              />
              {!restricted && (
                <SegmentedControl
                  label="Workspace role"
                  options={SHARE_ROLES.map((option) => ({ ...option, disabled: !owner }))}
                  value={board.org_role === 'owner' ? 'editor' : board.org_role}
                  onValueChange={(org_role) => {
                    if (org_role !== board.org_role) patch.mutate({ org_role });
                  }}
                />
              )}
            </div>
            <p className="text-sm text-fg-3">
              {restricted
                ? 'Only the owner and the people below can open this board.'
                : 'Everyone in the workspace can open this board; guests need to be added below.'}
            </p>
          </section>
          <section aria-labelledby="share-people" className="flex flex-col gap-2">
            <h3 id="share-people" className="text-sm font-medium text-fg-2">
              People with access
            </h3>
            {owner && (
              <Suspense fallback={<p className="text-sm text-fg-3">Loading…</p>}>
                <PeoplePicker
                  label="Add people"
                  placeholder="Add a person…"
                  value={null}
                  disabled={busy}
                  onChange={pick}
                />
              </Suspense>
            )}
            {members.isError ? (
              <p role="alert" className="text-sm text-bad">
                Could not load the people with access.
              </p>
            ) : (
              <ul className="m-0 flex list-none flex-col p-0" aria-label="People with access">
                {rows.map((member) => (
                  <MemberRow
                    key={member.principal}
                    member={member}
                    isOwnerRow={member.principal === board.owner_id}
                    canEdit={owner}
                    busy={busy}
                    onRole={(role) => {
                      change.mutate({ principal: member.principal, role });
                    }}
                    onRemove={() => {
                      remove.mutate(member.principal);
                    }}
                  />
                ))}
              </ul>
            )}
          </section>
        </DialogBody>
        <DialogFooter>
          <Button variant="ghost" onClick={() => void copy()}>
            <Icon icon={Link2} />
            Copy link
          </Button>
          <Button onClick={onClose}>Done</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
