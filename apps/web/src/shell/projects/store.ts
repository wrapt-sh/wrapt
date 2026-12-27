import type { Bootstrap } from '@wrapt/api-client/platform';
import type { WorkspaceProject } from './api';

/** One project of `bootstrap.projects`: id, slug, name, the caller's role and module switches. */
export type BootstrapProject = Bootstrap['projects'][number];

/**
 * What `GET /projects/{slug}` said about a slug that is not in `bootstrap.projects` (an archived
 * project, one added since boot, or one the person cannot open). Written by the guard; read by the
 * states.
 */
export type Resolution =
  | { kind: 'archived'; project: WorkspaceProject; access: BootstrapProject }
  | { kind: 'active'; project: WorkspaceProject; access: BootstrapProject }
  | { kind: 'no_access' };

export interface ProjectsState {
  /** True only when `bootstrap.isolation` is true (ADR-0112 rollout gate). */
  readonly enabled: boolean;
  readonly userId: string | null;
  /** The caller's active projects, in the order of the bootstrap. */
  readonly projects: readonly BootstrapProject[];
  /** The slug of the committed public location (set from the router's `onResolved`), if any. */
  readonly committedSlug: string | null;
  /**
   * The project a redirect in flight is going to (an old link, a renamed slug). Only the output
   * rewrite reads it, to prefix the redirect's URL; it is never the current project, and the
   * router's `onResolved` clears it once a navigation commits.
   */
  readonly redirectSlug: string | null;
  readonly resolutions: Readonly<Record<string, Resolution>>;
}

const INITIAL: ProjectsState = {
  enabled: false,
  userId: null,
  projects: [],
  committedSlug: null,
  redirectSlug: null,
  resolutions: {},
};

let state: ProjectsState = INITIAL;
const listeners = new Set<() => void>();

function publish(next: ProjectsState): void {
  state = next;
  for (const listener of [...listeners]) listener();
}

/** The current state. The object is replaced on every change, so it is a valid snapshot. */
export function getProjectsState(): ProjectsState {
  return state;
}

export function subscribeProjects(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/**
 * Called at boot and on every bootstrap refetch. The shell uses projects only when
 * `bootstrap.isolation` is true; with it off, every URL stays as it is today. A server that
 * predates PJ1a sends neither field: disabled, no projects.
 */
export function initProjects(bootstrap: Bootstrap): void {
  const partial = bootstrap as Partial<Bootstrap>;
  publish({
    enabled: partial.isolation === true,
    userId: partial.user?.id ?? null,
    projects: partial.projects ?? [],
    committedSlug: state.committedSlug,
    redirectSlug: state.redirectSlug,
    resolutions: {},
  });
}

/** Tests: back to "not initialised". */
export function resetProjects(): void {
  publish(INITIAL);
}

/** The router's `onResolved` calls this with the first segment of the committed public URL. */
export function setCommittedSlug(slug: string | null): void {
  if (state.committedSlug === slug) return;
  publish({ ...state, committedSlug: slug });
}

/** The guard carries the destination of a redirect here; `null` clears it. */
export function setRedirectSlug(slug: string | null): void {
  if (state.redirectSlug === slug) return;
  publish({ ...state, redirectSlug: slug });
}

/**
 * A navigation committed on `slug` (`null`: a shell page): it becomes the current project, the
 * redirect in flight is over, and a first location without a project (Inbox, Admin) starts in the
 * validated last project so the switcher, search, nav and Home agree from the first render.
 */
export function commitSlug(slug: string | null): void {
  const next = slug ?? state.committedSlug ?? pickLastProject(state) ?? null;
  if (state.committedSlug === next && state.redirectSlug === null) return;
  publish({ ...state, committedSlug: next, redirectSlug: null });
}

export function setResolution(slug: string, resolution: Resolution): void {
  publish({ ...state, resolutions: { ...state.resolutions, [slug]: resolution } });
}

export const lastProjectKey = (userId: string): string => `wrapt.lastProject.${userId}`;

/** A per-person convenience in localStorage; a blocked storage reads as "none". */
export function readLastProject(userId: string): string | null {
  try {
    return localStorage.getItem(lastProjectKey(userId));
  } catch {
    return null;
  }
}

export function writeLastProject(userId: string, slug: string): void {
  try {
    localStorage.setItem(lastProjectKey(userId), slug);
  } catch {
    // The preference is lost; the first project is the fallback.
  }
}

/**
 * The project an old link goes to: the last one, when it is still among the accessible active
 * projects of the bootstrap, else the first.
 */
export function pickLastProject(current: ProjectsState): string | undefined {
  const stored = current.userId === null ? null : readLastProject(current.userId);
  if (stored !== null && current.projects.some((p) => p.slug === stored)) return stored;
  return current.projects[0]?.slug;
}
