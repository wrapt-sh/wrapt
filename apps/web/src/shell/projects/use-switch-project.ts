import { useRouter, useRouterState } from '@tanstack/react-router';
import { use } from 'react';
import { ShellServicesContext } from '../services-context';
import { useProjectsState } from './selectors';
import { writeLastProject } from './store';

// A leaf on purpose, like `use-plugin-enabled`: `shell/sdk` re-exports it, so it reads the shell
// services through their context file and never imports `services.ts` (an import cycle).

/**
 * Opens an internal path (`/threads?new=1`) in the project `slug`, which becomes the current one:
 * a screen that shows an entity of another project (a peek) goes on in that project. Without a
 * slug, or while projects are off, it opens the path where the person is.
 */
export function useOpenInProject(): (slug: string | undefined, path: string) => void {
  const { enabled, committedSlug } = useProjectsState();
  const router = useRouter();
  return (slug, path) => {
    const project = slug ?? committedSlug;
    router.history.push(enabled && project !== null ? `/${project}${path}` : path);
  };
}

/**
 * The project switch of the rail's switcher (PRD-14 5.4), for any screen that offers one: writes
 * the person's last project and moves to the same module in the target project, or to its home
 * when the module is off there. `off` names the modules that are off in the target; without it
 * the bootstrap's switches for that slug are used.
 */
export function useSwitchProject(): (slug: string, off?: ReadonlySet<string>) => void {
  const services = use(ShellServicesContext);
  const state = useProjectsState();
  const router = useRouter();
  const pathname = useRouterState({ select: (s) => s.location.pathname });
  // The module of the current page (the internal path has no project), if it is one.
  const segment = `/${pathname.split('/')[1] ?? ''}`;
  const currentModule = services?.registry.modules.find((m) => m.basePath === segment);
  return (slug, off) => {
    const userId = state.userId ?? services?.user.id;
    if (userId !== undefined) writeLastProject(userId, slug);
    const switches =
      off ??
      new Set(
        (state.projects.find((p) => p.slug === slug)?.modules ?? [])
          .filter((m) => !m.enabled)
          .map((m) => m.id),
      );
    const keep = currentModule !== undefined && !switches.has(currentModule.id);
    router.history.push(keep ? `/${slug}${currentModule.basePath}` : `/${slug}`);
  };
}
