import {
  Button,
  Icon,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@wrapt/ui';
import { Plus, X } from 'lucide-react';
import { Suspense, useState } from 'react';
import { PeoplePicker, PersonAvatar, PersonName, useCurrentUser, usePerson } from '@/shell/sdk';
import { canEditMembers } from '../permissions';
import { addMember, removeMember } from '../requests';
import type { MemberRole, MemberView, Thread } from '../types';
import { Section } from './Section';
import { usePaneWrite } from './write';

const ROLE_LABEL: Record<MemberRole, string> = {
  owner: 'Owner',
  collaborator: 'Collaborator',
  viewer: 'Viewer',
};
const ADD_ROLES = [
  { value: 'collaborator', label: 'Collaborator' },
  { value: 'viewer', label: 'Viewer' },
] as const;

function MemberRow({
  member,
  removable,
  onRemove,
  busy,
}: {
  member: MemberView;
  removable: boolean;
  onRemove: () => void;
  busy: boolean;
}) {
  const { person } = usePerson(member.user_id);
  return (
    <li className="flex items-center gap-2 py-0.5 text-md">
      <PersonAvatar userId={member.user_id} />
      <span className="min-w-0 flex-1 truncate">
        <PersonName userId={member.user_id} />
      </span>
      <span className="text-sm text-fg-3">{ROLE_LABEL[member.role]}</span>
      {removable && member.role !== 'owner' ? (
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          aria-label={`Remove ${person?.display_name ?? 'member'}`}
          disabled={busy}
          onClick={onRemove}
        >
          <Icon icon={X} />
        </Button>
      ) : null}
    </li>
  );
}

function AddForm({ thread, onClose }: { thread: Thread; onClose: () => void }) {
  const [userId, setUserId] = useState<string | null>(null);
  const [role, setRole] = useState<'collaborator' | 'viewer'>('collaborator');
  const add = usePaneWrite(
    'Could not add the person',
    (vars: { user_id: string; role: MemberRole }, key) => addMember(thread.key, vars, key),
    onClose,
  );
  return (
    <div className="mt-2 flex flex-col gap-2">
      <Suspense fallback={<span className="text-sm text-fg-3">Loading people…</span>}>
        <PeoplePicker
          label="Person"
          placeholder="Choose a person"
          value={userId}
          onChange={setUserId}
        />
      </Suspense>
      <Select
        items={[...ADD_ROLES]}
        value={role}
        onValueChange={(next) => {
          if (next === 'collaborator' || next === 'viewer') setRole(next);
        }}
      >
        <SelectTrigger aria-label="Role">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {ADD_ROLES.map((r) => (
            <SelectItem key={r.value} value={r.value}>
              {r.label}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      <div className="flex gap-2">
        <Button
          type="button"
          size="sm"
          variant="primary"
          disabled={userId === null || add.isPending}
          onClick={() => {
            if (userId) add.mutate({ user_id: userId, role });
          }}
        >
          Add
        </Button>
        <Button type="button" size="sm" onClick={onClose}>
          Cancel
        </Button>
      </div>
    </div>
  );
}

/** Members: avatar, name and role; the owner and administrators add and remove people. */
export function MembersSection({ thread }: { thread: Thread }) {
  const viewer = useCurrentUser();
  const editable = canEditMembers(thread, viewer);
  const [adding, setAdding] = useState(false);
  const remove = usePaneWrite('Could not remove the person', (userId: string, key) =>
    removeMember(thread.key, userId, key),
  );
  return (
    <Section title="Members">
      <ul className="flex flex-col">
        {thread.members.map((member) => (
          <MemberRow
            key={member.user_id}
            member={member}
            removable={editable}
            busy={remove.isPending}
            onRemove={() => {
              remove.mutate(member.user_id);
            }}
          />
        ))}
      </ul>
      {editable && !adding ? (
        <Button
          type="button"
          variant="ghost"
          size="sm"
          className="mt-1 -ml-2"
          onClick={() => {
            setAdding(true);
          }}
        >
          <Icon icon={Plus} />
          Add person
        </Button>
      ) : null}
      {editable && adding ? (
        <AddForm
          thread={thread}
          onClose={() => {
            setAdding(false);
          }}
        />
      ) : null}
    </Section>
  );
}
