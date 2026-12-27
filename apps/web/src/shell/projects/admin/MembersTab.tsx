import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Plus } from 'lucide-react';
import { useState } from 'react';
import { useWriteState } from '@/data/write-guard';
import { PeoplePicker } from '@/shell/people/PeoplePicker';
import { PersonAvatar } from '@/shell/people/PersonAvatar';
import { usePersonName } from '@/shell/people/PersonName';
import { useShellServices } from '@/shell/services';
import { EmptyState, ErrorState, LoadingState } from '@/shell/states/States';
import type { ProjectMember, ProjectRole, WorkspaceProject } from '../api';
import { membersQuery, refreshProjectData } from './queries';
import { addMember, removeMember, setMemberRole } from './requests';
import { ErrorLine, PANEL_FOOT, Panel, SELECT_CLASS, TH } from './ui';
import { useProjectWrite } from './use-write';

const ROLES: readonly { value: ProjectRole; label: string }[] = [
  { value: 'admin', label: 'Project admin' },
  { value: 'member', label: 'Member' },
];

function MemberRow({
  member,
  slug,
  canEdit,
}: {
  member: ProjectMember;
  slug: string;
  canEdit: boolean;
}) {
  const { api } = useShellServices();
  const write = useWriteState();
  const { name } = usePersonName(member.user_id);
  const change = useProjectWrite(
    'change the role',
    (role: ProjectRole) => setMemberRole(api, slug, member.user_id, role),
    () => refreshProjectData(api, { bootstrap: true }),
  );
  const remove = useProjectWrite(
    'remove the person',
    () => removeMember(api, slug, member.user_id),
    () => refreshProjectData(api, { bootstrap: true }),
  );
  const error = change.error ?? remove.error;
  return (
    <tr className="border-b border-line align-middle last:border-b-0">
      <td className="px-2.5 py-2">
        <span className="flex items-center gap-2">
          <PersonAvatar userId={member.user_id} />
          {name}
        </span>
      </td>
      <td className="px-2.5 py-2">
        <select
          aria-label={`Role of ${name}`}
          className={SELECT_CLASS}
          value={member.role}
          disabled={!canEdit || write.disabled || change.pending}
          onChange={(event) => {
            change.run(event.target.value as ProjectRole);
          }}
        >
          {ROLES.map((role) => (
            <option key={role.value} value={role.value}>
              {role.label}
            </option>
          ))}
        </select>
        <ErrorLine>{error}</ErrorLine>
      </td>
      <td className="px-2.5 py-2 text-right">
        <Button
          size="sm"
          aria-label={`Remove ${name}`}
          disabled={!canEdit || write.disabled || remove.pending}
          onClick={() => {
            remove.run(undefined);
          }}
        >
          Remove
        </Button>
      </td>
    </tr>
  );
}

/**
 * The Members tab (`mockup` `prjMembers`): who is in the project with a role select, remove and
 * add. Names come from the people directory. The server refuses to leave a project without an
 * admin and the refusal is shown under the row. (The workspace role column of the mockup is not
 * in the members contract.)
 */
export function MembersTab({ project, canEdit }: { project: WorkspaceProject; canEdit: boolean }) {
  const { api } = useShellServices();
  const write = useWriteState();
  const members = useQuery(membersQuery(api, project.slug));
  const [person, setPerson] = useState<string | null>(null);
  const add = useProjectWrite(
    'add the person',
    (userId: string) => addMember(api, project.slug, userId, 'member'),
    async () => {
      setPerson(null);
      await refreshProjectData(api, { bootstrap: true });
    },
  );
  if (members.isPending) return <LoadingState label="Loading members" />;
  if (members.isError)
    return (
      <ErrorState
        title="Couldn't load the members"
        onRetry={() => {
          void members.refetch();
        }}
      />
    );
  return (
    <Panel
      title="Members"
      aside="Project admins configure modules, pipelines, pricing and integrations. Workspace admins can manage every project."
    >
      {members.data.items.length === 0 ? (
        <div className="px-3.5 pb-3.5">
          <EmptyState title="No members">Add the first person below.</EmptyState>
        </div>
      ) : (
        <div className="overflow-x-auto px-3.5 pb-3.5">
          <table aria-label="Members" className="w-full border-collapse text-md">
            <thead>
              <tr className="border-b border-line text-left text-[11.5px] text-fg-3">
                <th className={TH}>Person</th>
                <th className={TH}>Project role</th>
                <th className="px-2.5 py-1.5">
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {members.data.items.map((member) => (
                <MemberRow
                  key={member.user_id}
                  member={member}
                  slug={project.slug}
                  canEdit={canEdit}
                />
              ))}
            </tbody>
          </table>
        </div>
      )}
      {canEdit ? (
        <div className={PANEL_FOOT}>
          <PeoplePicker label="Add a person" value={person} onChange={setPerson} />
          <Button
            disabled={person === null || write.disabled || add.pending}
            onClick={() => {
              if (person !== null) add.run(person);
            }}
          >
            <Plus aria-hidden="true" className="size-3.5" />
            Add to project
          </Button>
          <ErrorLine>{add.error}</ErrorLine>
        </div>
      ) : null}
    </Panel>
  );
}
