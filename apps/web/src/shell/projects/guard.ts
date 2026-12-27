import { throwReplaceRedirect } from '@/shell/routes/control-flow';
import type { RouterContext } from '@/shell/routes/root';
import { lookupProject, lookupProjectModules, type WorkspaceProject } from './api';
import { moduleSegmentsOf, firstSegment, slugOfPublicPath } from './rewrite';
import {
  getProjectsState,
  commitSlug,
  pickLastProject,
  setRedirectSlug,
  setResolution,
  type BootstrapProject,
  writeLastProject,
} from './store';

export interface ProjectGuardLocation {
  /** The internal pathname (the project is stripped): `/tasks`. */
  pathname: string;
  /** The public URL (path, search and hash): `/halcyon/tasks?view=list`. */
  publicHref: string;
  search: Record<string, unknown>;
  hash: string;
}

export interface ProjectGuardArgs {
  context: RouterContext;
  location: ProjectGuardLocation;
  /** True while the router only preloads the route: the guard then writes nothing. */
  preload?: boolean;
  /** The navigation's controller: its signal cancels the lookup; a cancelled one writes nothing. */
  abortController?: AbortController;
}

const PUBLIC_BASE = 'http://project.invalid';

/**
 * The project guard (plan D2), run after the onboarding guard from the root `beforeLoad`. Only
 * active when `bootstrap.isolation` is true.
 *
 * - An old link (a module path or Home without a project) is replaced by the same location under
 *   the last project, validated against the person's active projects, else the first. The guard
 *   carries the destination in the store's redirect slug so the output rewrite supplies the
 *   prefix; the current project changes only when the navigation commits (`onResolved`). A
 *   location that already carries a project never matches, so it never loops. Preloads write
 *   nothing. With no project at all there is nowhere to go and an old link is left as it is.
 * - A slug in the bootstrap passes with no call.
 * - Any other slug (also for a person without projects) asks `GET /projects/{slug}`: a renamed
 *   project (the old slug still resolves)
 *   is replaced by its canonical slug; an archived or unlisted project is remembered for the
 *   archived banner; a refusal (403 or 404) is the no-access state.
 *
 * The module-off state is read from the bootstrap by the layout, not here.
 */
export async function projectGuard({
  context,
  location,
  preload = false,
  abortController,
}: ProjectGuardArgs): Promise<void> {
  const state = getProjectsState();
  if (!state.enabled) return;
  const { shell } = context;
  const moduleSegments = moduleSegmentsOf(shell.registry.modules.map((m) => m.basePath));
  const publicPath = new URL(location.publicHref, PUBLIC_BASE).pathname;
  const slug = slugOfPublicPath(publicPath, moduleSegments);

  if (slug === null) {
    const first = firstSegment(location.pathname);
    const oldLink = location.pathname === '/' || moduleSegments.has(first);
    if (!oldLink || preload) return;
    const target = pickLastProject(state);
    if (target === undefined) return;
    setRedirectSlug(target);
    replaceInternal(location);
  }

  if (state.projects.some((p) => p.slug === slug)) return;

  const signal = abortController?.signal;
  const found = await lookupProject(shell.api, slug, signal);
  // A cancelled navigation writes nothing: another one owns the current project now.
  if (signal?.aborted) return;
  if (found.kind === 'refused') {
    setResolution(slug, { kind: 'no_access' });
    return;
  }
  const { project } = found;
  if (project.slug !== slug) {
    if (preload) return;
    setRedirectSlug(project.slug);
    replaceInternal(location);
  }
  const modules = await lookupProjectModules(shell.api, project.slug, signal);
  if (signal?.aborted) return;
  setResolution(slug, {
    kind: project.status === 'archived' ? 'archived' : 'active',
    project,
    access: accessOf(project, modules, shell.user.role),
  });
}

/**
 * The bootstrap-shaped record of a project the guard resolved: identity from the project, module
 * states from its switches. The caller's role is not on the project; a workspace admin is `admin`
 * there (ADR-0112), anyone else reads as a member.
 */
function accessOf(
  project: WorkspaceProject,
  modules: BootstrapProject['modules'],
  role: string,
): BootstrapProject {
  return {
    id: project.id,
    slug: project.slug,
    name: project.name,
    currency: project.currency,
    role: role === 'admin' ? 'admin' : 'member',
    modules,
  };
}

/**
 * Replaces the location with itself: the output rewrite now prefixes the committed project.
 *
 * The router compares the internal href and the history state of a commit with the current ones
 * and, when both are equal, loads again without touching the history. The internal location is
 * the same here (only its public URL changes), so the entry carries a state flag to make the
 * commit real; without it the URL would stay unprefixed and the guard would redirect forever.
 */
function replaceInternal(location: ProjectGuardLocation): never {
  return throwReplaceRedirect({
    to: location.pathname,
    search: location.search,
    hash: location.hash,
    state: { projectRedirect: true },
  });
}

/**
 * The router's `onResolved` (and the initial location) call this with the committed public URL:
 * its project becomes the current one and, when the person is in it, their last project. A shell
 * path (Inbox, Settings, Admin) has no project: it keeps the one the person was in, and a first
 * location on a shell path starts in the validated last project (else the first).
 */
export function commitResolvedLocation(
  publicHref: string,
  moduleSegments: ReadonlySet<string>,
): void {
  const state = getProjectsState();
  if (!state.enabled) return;
  const slug = slugOfPublicPath(new URL(publicHref, PUBLIC_BASE).pathname, moduleSegments);
  commitSlug(slug);
  if (slug === null) return;
  if (state.userId !== null && state.projects.some((p) => p.slug === slug)) {
    writeLastProject(state.userId, slug);
  }
}
