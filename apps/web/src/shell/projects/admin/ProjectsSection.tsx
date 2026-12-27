import { Button, Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Plus } from 'lucide-react';
import { useState } from 'react';
import { SectionFrame } from '@/shell/settings/SectionFrame';
import { useShellServices } from '@/shell/services';
import { EmptyState, ErrorState, LoadingState } from '@/shell/states/States';
import { WriteGate } from '@/shell/states/WriteGate';
import { useProjectsState } from '../current';
import { projectsListQuery } from '../queries';
import { NewProjectDialog, type CreatedProject } from './NewProjectDialog';
import { ProjectList } from './ProjectList';
import { ProjectPage, type ProjectTab } from './ProjectPage';

interface Opened {
  id: string;
  tab: ProjectTab;
  notices?: readonly string[];
}

/**
 * Admin → Projects (PRD-14 §5.4, `mockup` `projectsBody`): the project list, a project's page with
 * its five tabs and New project. A workspace admin lists every project, archived ones included;
 * a project admin lists the projects they are in and manages their own. The open project and tab
 * are local to the section.
 */
export function ProjectsSection() {
  const { api, user } = useShellServices();
  const { enabled: isolation } = useProjectsState();
  const isWorkspaceAdmin = user.role === 'admin';
  const projects = useQuery(projectsListQuery(api, isWorkspaceAdmin ? 'all' : 'mine'));
  const [opened, setOpened] = useState<Opened | null>(null);
  const [creating, setCreating] = useState(false);

  const entries = projects.data?.items ?? [];
  const entry = opened ? entries.find((e) => e.project.id === opened.id) : undefined;

  return (
    <SectionFrame
      title="Projects"
      lead="Each project has its own modules, members, repos and integrations."
      actions={
        isWorkspaceAdmin && isolation ? (
          <WriteGate>
            {(disabled) => (
              <Button
                variant="primary"
                disabled={disabled}
                onClick={() => {
                  setCreating(true);
                }}
              >
                <Icon icon={Plus} size={14} />
                New project
              </Button>
            )}
          </WriteGate>
        ) : null
      }
    >
      {projects.isPending && <LoadingState label="Loading projects" />}
      {projects.isError && (
        <ErrorState
          title="Couldn't load the projects"
          onRetry={() => {
            void projects.refetch();
          }}
        />
      )}
      {projects.data && opened === null && entries.length === 0 && (
        <EmptyState title="No projects">There is no project you can manage yet.</EmptyState>
      )}
      {projects.data && opened === null && entries.length > 0 && (
        <ProjectList
          entries={entries}
          onOpen={(id) => {
            setOpened({ id, tab: 'general' });
          }}
        />
      )}
      {projects.data && opened !== null && entry === undefined && (
        <LoadingState label="Loading the project" />
      )}
      {opened !== null && entry !== undefined && (
        <ProjectPage
          entry={entry}
          isWorkspaceAdmin={isWorkspaceAdmin}
          tab={opened.tab}
          notices={opened.notices}
          onTab={(tab) => {
            setOpened({ ...opened, tab });
          }}
          onBack={() => {
            setOpened(null);
          }}
        />
      )}
      {isWorkspaceAdmin && (
        <NewProjectDialog
          open={creating}
          onOpenChange={setCreating}
          onCreated={({ project, notices, tab }: CreatedProject) => {
            setOpened({ id: project.id, tab, notices });
          }}
        />
      )}
    </SectionFrame>
  );
}
