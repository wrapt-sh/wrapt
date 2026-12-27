import type { ModuleManifest, ModuleSetupSpec, Role } from '../sdk/manifest';
import type { BootstrapProject } from '../projects/store';
import { setupParam } from '../routes/search-params';

/** A module whose setup is shown instead of its screen. */
export interface PendingSetup {
  manifest: ModuleManifest;
  spec: ModuleSetupSpec;
  project: BootstrapProject;
  /** Opened from the settings (`?setup=1`): it is shown although it ended before. */
  again: boolean;
}

export interface PendingSetupInput {
  manifest: ModuleManifest;
  project: BootstrapProject | undefined;
  /** The workspace role of the person. */
  role: Role;
  pathname: string;
  /** The search of the address: `setup=1` opens the setup again. */
  search: { peek?: unknown; setup?: unknown };
  /** The setup ended, or was not needed, since the app started. */
  passed: boolean;
}

/** Whether the person may answer the questions: a project's administrators, or the workspace's. */
export function mayComplete(
  spec: ModuleSetupSpec,
  role: Role,
  projectRole: BootstrapProject['role'],
): boolean {
  return role === 'admin' || (spec.asks === 'project_admin' && projectRole === 'admin');
}

/** The module's own pages: its base path and its tabs. A link to one item is not among them. */
function isOwnPage(manifest: ModuleManifest, pathname: string): boolean {
  const path = pathname.length > 1 ? pathname.replace(/\/+$/, '') : pathname;
  return path === manifest.basePath || (manifest.tabs ?? []).some((tab) => tab.to === path);
}

/**
 * Whether opening a module shows its setup (PRD-15 section 5.5): somebody who may complete it opens one
 * of the module's own pages in a project where nobody finished or skipped it. Everybody else, and
 * every link to one item, gets the module itself.
 */
export function pendingSetupOf(input: PendingSetupInput): PendingSetup | null {
  const { manifest, project, role, pathname, search, passed } = input;
  const spec = manifest.setup;
  if (spec === undefined || project === undefined) return null;
  const entry = project.modules.find((m) => m.id === manifest.id);
  // A module the server does not list cannot keep a record, so it is not asked about.
  if (entry?.enabled !== true || !mayComplete(spec, role, project.role)) return null;
  const pending = { manifest, spec, project };
  if (setupParam.parse(search.setup) === 1) return { ...pending, again: true };
  if (entry.setup !== undefined || passed || search.peek !== undefined) return null;
  return isOwnPage(manifest, pathname) ? { ...pending, again: false } : null;
}
