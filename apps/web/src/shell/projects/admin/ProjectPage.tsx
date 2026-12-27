import { Button, Pill } from '@wrapt/ui';
import { useRouter } from '@tanstack/react-router';
import { ChevronLeft } from 'lucide-react';
import { useShellServices } from '@/shell/services';
import type { ProjectListEntry } from '../api';
import { useProjectsState } from '../current';
import { ProjectDot } from '../ProjectChip';
import { writeLastProject } from '../store';
import { GeneralTab } from './GeneralTab';
import { IntegrationsTab } from './IntegrationsTab';
import { MembersTab } from './MembersTab';
import { ModulesTab } from './ModulesTab';
import { ReposTab } from './ReposTab';

export const PROJECT_TABS = [
  { id: 'general', label: 'General' },
  { id: 'modules', label: 'Modules' },
  { id: 'members', label: 'Members' },
  { id: 'repos', label: 'Repos' },
  { id: 'integrations', label: 'Integrations' },
] as const;
export type ProjectTab = (typeof PROJECT_TABS)[number]['id'];

/**
 * One project (`mockup` `prjPage`): the head, the five tabs and the open tab. A person who is not
 * an admin of the project (nor a workspace admin) sees every tab read-only; an archived project is
 * read-only for everybody, and only its General tab can restore it.
 */
export function ProjectPage({
  entry,
  isWorkspaceAdmin,
  tab,
  onTab,
  onBack,
  notices,
}: {
  entry: ProjectListEntry;
  isWorkspaceAdmin: boolean;
  tab: ProjectTab;
  onTab: (tab: ProjectTab) => void;
  onBack: () => void;
  /** What a step of the New project workflow left undone. */
  notices?: readonly string[] | undefined;
}) {
  const { project } = entry;
  const router = useRouter();
  const { user } = useShellServices();
  const state = useProjectsState();
  // Members and workspace admins (archived projects included) can switch to it (`prjPage`).
  const canSwitch = isWorkspaceAdmin || entry.role != null;
  const manages = isWorkspaceAdmin || entry.role === 'admin';
  const canEdit = manages && project.status === 'active';
  const archived = project.status === 'archived';
  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center gap-3.5">
        <Button size="sm" onClick={onBack}>
          <ChevronLeft aria-hidden="true" className="size-3.5" />
          All projects
        </Button>
        <div className="flex items-center gap-2">
          <ProjectDot slug={project.slug} />
          <h3 className="m-0 text-[17px] font-semibold">{project.name}</h3>
          <span className="font-mono text-fg-3">/{project.slug}</span>
          {archived ? <Pill variant="idle">Archived</Pill> : null}
        </div>
        <span className="flex-1" />
        {canSwitch ? (
          <Button
            size="sm"
            onClick={() => {
              writeLastProject(state.userId ?? user.id, project.slug);
              router.history.push(`/${project.slug}`);
            }}
          >
            Switch to this project
          </Button>
        ) : null}
      </div>
      {notices && notices.length > 0 ? (
        <div
          role="alert"
          className="rounded-[7px] bg-[color-mix(in_oklab,var(--warn)_14%,var(--surface))] px-3 py-[9px] text-[12.5px]"
        >
          <p className="font-medium">{project.name} was created, but not every step finished.</p>
          <ul className="list-disc pl-4">
            {notices.map((notice) => (
              <li key={notice}>{notice}</li>
            ))}
          </ul>
          <p>Finish them on the tabs below; nothing was lost.</p>
        </div>
      ) : null}
      <nav aria-label="Project sections" className="flex gap-0.5 border-b border-line">
        {PROJECT_TABS.map((t) => (
          <button
            key={t.id}
            type="button"
            aria-current={tab === t.id ? 'page' : 'false'}
            className="-mb-px border-b-2 border-transparent px-2.5 py-2 text-md text-fg-2 hover:text-fg aria-[current=page]:border-fg aria-[current=page]:font-medium aria-[current=page]:text-fg"
            onClick={() => {
              onTab(t.id);
            }}
          >
            {t.label}
          </button>
        ))}
      </nav>
      {tab === 'general' && (
        <GeneralTab
          key={`${project.id}:${String(project.version)}`}
          project={project}
          canEdit={canEdit}
          isWorkspaceAdmin={isWorkspaceAdmin}
        />
      )}
      {tab === 'modules' && <ModulesTab project={project} canEdit={canEdit} />}
      {tab === 'members' && <MembersTab project={project} canEdit={canEdit} />}
      {tab === 'repos' && <ReposTab project={project} canEdit={canEdit} />}
      {tab === 'integrations' && <IntegrationsTab project={project} canEdit={canEdit} />}
    </div>
  );
}
