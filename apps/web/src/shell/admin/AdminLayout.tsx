import { Link, Outlet, useParams } from '@tanstack/react-router';
import { useId } from 'react';
import { useProjects } from '@/shell/projects/current';
import { useShellServices } from '@/shell/services';
import { NoAccessState } from '@/shell/states/States';
import { ADMIN_GROUPS, ADMIN_SECTIONS, SINGLE_USER_HIDDEN, adminGroupOf } from './sections';
import { useSingleUser } from './single-user';

const itemKey = (module: string, section: string) => `${module}.${section}`;

const LINK =
  'block rounded-sm px-2.5 py-1.5 text-md text-fg-2 hover:bg-hover hover:text-fg data-[status=active]:bg-sunken data-[status=active]:font-medium data-[status=active]:text-fg';

/** A group's subheading (mockup `.admin-nav-h`): the eyebrow style; hidden in the narrow row. */
const GROUP_LABEL =
  'hidden px-2.5 pt-3 pb-1 text-2xs font-medium tracking-eyebrow text-fg-3 uppercase md:block';

interface MenuItem {
  key: string;
  param: string;
  title: string;
}

/** One group of the menu: its subheading and its links; the list is named by the subheading. */
function MenuGroup({ title, items, first }: { title: string; items: MenuItem[]; first: boolean }) {
  const id = useId();
  return (
    <div className="flex shrink-0 flex-row md:flex-col">
      <span id={id} className={first ? `${GROUP_LABEL} md:pt-0` : GROUP_LABEL}>
        {title}
      </span>
      <ul aria-labelledby={id} className="flex flex-row gap-1 md:flex-col">
        {items.map((item) => (
          <li key={item.key}>
            <Link to="/admin/$section" params={{ section: item.param }} className={LINK}>
              {item.title}
            </Link>
          </li>
        ))}
      </ul>
    </div>
  );
}

/**
 * `/admin`: for admins only; a member or guest sees the no-access state (the server refuses the
 * calls as well). The menu has four groups under subheadings (admin-menu-groups plan D1): in each,
 * the shell's sections, then the modules' (`/admin/<module>.<id>`) by order. A single-user Wrapt
 * leaves Users, Sign-in and Grants out (plan D6), also while the instance view loads.
 */
export function AdminLayout() {
  const { registry, user, features } = useShellServices();
  const { projects } = useProjects();
  const { section } = useParams({ strict: false });
  const singleUser = useSingleUser();
  const workspaceAdmin = user.role === 'admin';
  // The one section a project admin reaches without being a workspace admin (PRD-14 FR-50).
  const projectAdminOnly =
    !workspaceAdmin && section === 'projects' && projects.some((p) => p.role === 'admin');
  if (projectAdminOnly) {
    return (
      <div className="flex flex-col gap-4 px-4 py-4 md:flex-row md:gap-8">
        <nav aria-label="Admin sections" className="shrink-0 md:w-48">
          <ul className="flex flex-row gap-1 overflow-x-auto md:flex-col">
            <li>
              <Link to="/admin/$section" params={{ section: 'projects' }} className={LINK}>
                Projects
              </Link>
            </li>
          </ul>
        </nav>
        <div className="min-w-0 flex-1">
          <Outlet />
        </div>
      </div>
    );
  }
  if (!workspaceAdmin) {
    return (
      <NoAccessState title="Admin is for admins">
        Your role can&apos;t open this area. Ask an admin if you need something changed.
      </NoAccessState>
    );
  }
  const modules = registry.sectionsFor('admin', { role: user.role, features });
  const hidden = (id: string) => singleUser !== false && SINGLE_USER_HIDDEN.includes(id);
  const groups = ADMIN_GROUPS.map((group) => ({
    ...group,
    items: [
      ...ADMIN_SECTIONS.filter((s) => s.group === group.id && !hidden(s.id)).map((s): MenuItem => ({
        key: s.id,
        param: s.id,
        title: 'menuTitle' in s ? s.menuTitle : s.title,
      })),
      ...modules
        .filter((m) => adminGroupOf(m.section) === group.id)
        .map(({ module, section: s }): MenuItem => ({
          key: itemKey(module.id, s.id),
          param: itemKey(module.id, s.id),
          title: s.title,
        })),
    ],
  })).filter((group) => group.items.length > 0);
  return (
    <div className="flex flex-col gap-4 px-4 py-4 md:flex-row md:gap-8">
      <nav aria-label="Admin sections" className="shrink-0 md:w-48">
        <div className="flex flex-row gap-1 overflow-x-auto md:flex-col md:gap-0">
          {groups.map((group, i) => (
            <MenuGroup key={group.id} title={group.title} items={group.items} first={i === 0} />
          ))}
        </div>
      </nav>
      <div className="min-w-0 flex-1">
        <Outlet />
      </div>
    </div>
  );
}
