import {
  Menu,
  MenuContent,
  MenuGroup,
  MenuGroupLabel,
  MenuItem,
  MenuSeparator,
  MenuTrigger,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { ChevronDown, Settings } from 'lucide-react';
import { RailTip } from '@/shell/frame/RailItem';
import { usePhoneLayout } from '@/shell/frame/use-phone-layout';
import { useShellServices } from '@/shell/services';
import { useProjectsState } from './current';
import { ProjectDot } from './ProjectChip';
import { projectsListQuery } from './queries';
import { useSwitchProject } from './use-switch-project';

interface Row {
  slug: string;
  name: string;
  /** The module ids that are off in it. */
  off: ReadonlySet<string>;
  label: string;
}

const ROLE_LABEL = { admin: 'Admin', member: 'Member' } as const;

/**
 * The project switcher under the brand mark in the module rail (`mockup` `prjSwitcherHTML`, PRD-14
 * 5.4): the current project's colour square (its name stays as hidden text), and a menu, opening to
 * the right of the rail, of the person's projects, the other projects for a workspace admin, and
 * "Manage projects". Rendered only while projects are enabled (isolation on).
 */
export function ProjectSwitcher() {
  const state = useProjectsState();
  if (!state.enabled || state.projects.length === 0) return null;
  return <SwitcherMenu />;
}

function SwitcherMenu() {
  const { api, user } = useShellServices();
  const state = useProjectsState();
  const phone = usePhoneLayout();
  const switchProject = useSwitchProject();
  const isWorkspaceAdmin = user.role === 'admin';
  const canManage = isWorkspaceAdmin || state.projects.some((p) => p.role === 'admin');
  const all = useQuery({
    ...projectsListQuery(api, 'all'),
    // The bootstrap lists every active project as `admin` for a workspace admin, so only this
    // list's nullable `role` (null: not a member) tells their projects from the others.
    enabled: isWorkspaceAdmin,
  });

  const currentSlug = state.committedSlug ?? state.projects[0]?.slug ?? '';
  const resolution = state.resolutions[currentSlug];
  const currentName =
    state.projects.find((p) => p.slug === currentSlug)?.name ??
    (resolution && resolution.kind !== 'no_access' ? resolution.project.name : currentSlug);

  const toRow = (slug: string, name: string, off: ReadonlySet<string>, label: string): Row => ({
    slug,
    name,
    off,
    label,
  });
  const fromBootstrap: Row[] = state.projects.map((p) =>
    toRow(
      p.slug,
      p.name,
      new Set(p.modules.filter((m) => !m.enabled).map((m) => m.id)),
      ROLE_LABEL[p.role],
    ),
  );
  const active = (all.data?.items ?? []).filter((entry) => entry.project.status === 'active');
  const partitioned = isWorkspaceAdmin && all.data !== undefined;
  const mine: Row[] = partitioned
    ? active
        .filter((entry) => entry.role != null)
        .map((entry) =>
          toRow(
            entry.project.slug,
            entry.project.name,
            new Set(entry.modules_off),
            ROLE_LABEL[entry.role === 'admin' ? 'admin' : 'member'],
          ),
        )
    : fromBootstrap;
  const others: Row[] = partitioned
    ? active
        .filter((entry) => entry.role == null)
        .map((entry) =>
          toRow(
            entry.project.slug,
            entry.project.name,
            new Set(entry.modules_off),
            'Workspace admin',
          ),
        )
    : [];

  function pick(target: Row) {
    switchProject(target.slug, target.off);
  }

  const renderRow = (row: Row) => {
    const current = row.slug === currentSlug;
    return (
      <MenuItem
        key={row.slug}
        checked={current}
        aria-current={current ? 'true' : undefined}
        onClick={() => {
          pick(row);
        }}
      >
        <ProjectDot slug={row.slug} />
        <span className="flex-1 truncate">{row.name}</span>
        <span className="text-xs text-fg-3">{row.label}</span>
      </MenuItem>
    );
  };

  return (
    <Menu>
      <RailTip tip={`Project: ${currentName}`}>
        <MenuTrigger
          aria-label={`Project: ${currentName}`}
          className={
            phone
              ? 'flex h-11 min-w-11 flex-none items-center gap-1.5 rounded-md px-2 text-fg hover:bg-hover focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent'
              : 'mb-1 flex size-[34px] flex-none items-center justify-center rounded-md text-fg hover:bg-hover focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent'
          }
        >
          <ProjectDot slug={currentSlug} className="size-4 rounded-[5px]" />
          {phone ? (
            <>
              <span className="max-w-[120px] truncate text-[13.5px] font-medium">
                {currentName}
              </span>
              <ChevronDown size={14} aria-hidden="true" className="text-fg-3" />
            </>
          ) : (
            <span className="sr-only">{currentName}</span>
          )}
        </MenuTrigger>
      </RailTip>
      <MenuContent
        side={phone ? 'bottom' : 'right'}
        align="start"
        aria-label="Projects"
        className="min-w-[260px]"
      >
        <MenuGroup>
          <MenuGroupLabel>Your projects</MenuGroupLabel>
          {mine.map(renderRow)}
        </MenuGroup>
        {others.length > 0 && (
          <>
            <MenuSeparator />
            <MenuGroup>
              <MenuGroupLabel>Other projects</MenuGroupLabel>
              {others.map(renderRow)}
            </MenuGroup>
          </>
        )}
        {canManage && (
          <>
            <MenuSeparator />
            <MenuItem
              icon={Settings}
              render={<Link to="/admin/$section" params={{ section: 'projects' }} />}
            >
              Manage projects
            </MenuItem>
          </>
        )}
      </MenuContent>
    </Menu>
  );
}
