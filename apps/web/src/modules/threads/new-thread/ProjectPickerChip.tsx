import { Icon, Popover, PopoverContent, PopoverTrigger } from '@wrapt/ui';
import { Check, ChevronDown, Folder, GitBranch } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { ProjectDot, useCurrentProject, useProjects, useSwitchProject } from '@/shell/sdk';
import type { DraftProps } from './draft';
import {
  META_CHIP,
  OPT,
  POP,
  PopFoot,
  PopHead,
  PopRow,
  PopSep,
  WIDTH,
  WithError,
} from './popover-parts';

/** Shown under "Repos it will check out" when the project binds none (mockup `projectChip`). */
const NO_REPOS = 'No repos. The agent still has the project’s context.';

/**
 * The project chip (mockup `projectChip`): the current project's name; the popover lists the
 * person's active projects and the repos the thread will check out. Picking another project
 * switches the app to it (the draft keeps only its text). While projects are off there is one
 * project and nothing to switch to, so the popover shows its repos only.
 */
export function ProjectPickerChip({ project, error }: DraftProps): ReactNode {
  const [open, setOpen] = useState(false);
  const { enabled, projects } = useProjects();
  const current = useCurrentProject();
  const switchProject = useSwitchProject();
  const name = current?.name ?? project?.name;
  if (name === undefined) return null;
  const slug = current?.slug ?? project?.slug;
  const repos = project?.repos ?? [];
  return (
    <WithError error={error}>
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger className={META_CHIP} title="Project and the repos it checks out">
          <Icon icon={Folder} size={15} />
          <b className="truncate">{name}</b>
          <Icon icon={ChevronDown} size={13} className="text-fg-3" />
        </PopoverTrigger>
        <PopoverContent
          side="top"
          align="start"
          aria-label="Project"
          className={`${WIDTH.wide} ${POP}`}
        >
          {enabled ? (
            <>
              <PopHead>Project</PopHead>
              {projects.map((p) => (
                <button
                  key={p.slug}
                  type="button"
                  className={OPT}
                  aria-current={p.slug === slug ? 'true' : undefined}
                  onClick={() => {
                    setOpen(false);
                    if (p.slug !== slug) switchProject(p.slug);
                  }}
                >
                  <ProjectDot slug={p.slug} />
                  <span className="min-w-0 flex-1 truncate">{p.name}</span>
                  {p.slug === slug ? <Icon icon={Check} size={14} /> : null}
                </button>
              ))}
              <PopSep />
            </>
          ) : null}
          <PopHead>Repos it will check out ({repos.length})</PopHead>
          {repos.length > 0 ? (
            repos.map((r) => (
              <PopRow key={r.repo}>
                <Icon icon={GitBranch} size={14} className="flex-none" />
                <span className="min-w-0 flex-1 truncate font-mono">{r.repo}</span>
                <span className="font-mono text-fg-3">{r.base_branch}</span>
              </PopRow>
            ))
          ) : (
            <PopRow className="text-fg-3">{NO_REPOS}</PopRow>
          )}
          {enabled ? <PopFoot>Picking another project switches the app to it.</PopFoot> : null}
        </PopoverContent>
      </Popover>
    </WithError>
  );
}
