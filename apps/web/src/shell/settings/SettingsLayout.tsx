import { Link, Outlet } from '@tanstack/react-router';
import { useShellServices } from '@/shell/services';
import { SETTINGS_SECTIONS } from './sections';

const LINK =
  'block rounded-sm px-2.5 py-1.5 text-md text-fg-2 hover:bg-hover hover:text-fg data-[status=active]:bg-sunken data-[status=active]:font-medium data-[status=active]:text-fg';

/**
 * `/settings`: the section list on the left (the shell's sections, then those of the modules the
 * viewer can see, `/settings/<module>.<id>`) and the chosen section on the right. The view bar
 * owns the `h1`.
 */
export function SettingsLayout() {
  const { registry, user, features } = useShellServices();
  const modules = registry.sectionsFor('settings', { role: user.role, features });
  return (
    <div className="flex flex-col gap-4 px-4 py-4 md:flex-row md:gap-8">
      <nav aria-label="Settings sections" className="shrink-0 md:w-48">
        <ul className="flex flex-row gap-1 overflow-x-auto md:flex-col">
          {SETTINGS_SECTIONS.map((section) => (
            <li key={section.id}>
              <Link to="/settings/$section" params={{ section: section.id }} className={LINK}>
                {section.title}
              </Link>
            </li>
          ))}
          {modules.map(({ module, section }) => (
            <li key={`${module.id}.${section.id}`}>
              <Link
                to="/settings/$section"
                params={{ section: `${module.id}.${section.id}` }}
                className={LINK}
              >
                {section.title}
              </Link>
            </li>
          ))}
        </ul>
      </nav>
      <div className="min-w-0 flex-1">
        <Outlet />
      </div>
    </div>
  );
}
