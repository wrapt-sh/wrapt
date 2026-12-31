import { FIRST_PARTY_PLUGINS } from '../plugins/first-party.gen';
import { getProjectsState, type ProjectsState } from './store';

/**
 * ADR-0112 "URLs and navigation": the first path segment is a project slug unless it is one of
 * these shell segments or a module base path.
 */
export const RESERVED_SEGMENTS: readonly string[] = [
  'inbox',
  'review',
  'search',
  'r',
  'settings',
  'admin',
  'join',
  'invite',
  'welcome',
  'setup',
  'mcp',
  'api',
  'auth',
  'login',
  'signup',
  'reset',
  'assets',
  'plugins',
];

/** `^[a-z][a-z0-9-]{1,39}$` of the server's slug rule. */
const SLUG_FORMAT = /^[a-z][a-z0-9-]{1,39}$/;

/** `/halcyon/crm/x` gives `halcyon`; `/` gives the empty string. */
export function firstSegment(pathname: string): string {
  return pathname.split('/')[1] ?? '';
}

/**
 * The module base paths of a registry as segment names (`/tasks` gives `tasks`), and those of the
 * plugins that are not installed: no project can have such a slug, and an old link to one is to
 * say that the plugin is missing, not that a project is.
 */
export function moduleSegmentsOf(basePaths: readonly string[]): ReadonlySet<string> {
  const plugins = FIRST_PARTY_PLUGINS.map((plugin) => plugin.path ?? '');
  return new Set([...basePaths, ...plugins].map(firstSegment).filter((s) => s !== ''));
}

/** Whether `segment` names a project: a slug that is neither reserved nor a module's base path. */
export function isProjectSegment(segment: string, moduleSegments: ReadonlySet<string>): boolean {
  return (
    SLUG_FORMAT.test(segment) &&
    !RESERVED_SEGMENTS.includes(segment) &&
    !moduleSegments.has(segment)
  );
}

/** The slug in a public pathname, or `null` when the path has none (a shell or an old link). */
export function slugOfPublicPath(
  pathname: string,
  moduleSegments: ReadonlySet<string>,
): string | null {
  const segment = firstSegment(pathname);
  return isProjectSegment(segment, moduleSegments) ? segment : null;
}

export interface ProjectsRewriteOptions {
  /** `basePath` of every module of the registry (`/tasks`). */
  moduleBasePaths: readonly string[];
  /** Tests; the app reads the store. */
  getState?: () => ProjectsState;
}

export interface ProjectsRewrite {
  input: ({ url }: { url: URL }) => URL;
  output: ({ url }: { url: URL }) => URL;
}

/**
 * The router's `rewrite` option (plan D1, D1a). Internal route ids and module code keep their
 * paths (`/tasks/...`); the public URL carries the project (`/halcyon/tasks/...`).
 *
 * Both directions are pure: the router calls them when it builds an `href`, preloads and parses,
 * so they only read the store. Projects are used only when `bootstrap.isolation` is true; until
 * then both are the identity and every URL is what it is today.
 */
export function createProjectsRewrite({
  moduleBasePaths,
  getState = getProjectsState,
}: ProjectsRewriteOptions): ProjectsRewrite {
  const moduleSegments = moduleSegmentsOf(moduleBasePaths);
  return {
    input: ({ url }) => {
      if (!getState().enabled) return url;
      const slug = slugOfPublicPath(url.pathname, moduleSegments);
      if (slug === null) return url;
      const next = new URL(url);
      const rest = url.pathname.slice(slug.length + 1);
      next.pathname = rest === '' ? '/' : rest;
      return next;
    },
    output: ({ url }) => {
      const { enabled, committedSlug, redirectSlug } = getState();
      const slug = redirectSlug ?? committedSlug;
      if (!enabled || slug === null) return url;
      const isHome = url.pathname === '/';
      if (!isHome && !moduleSegments.has(firstSegment(url.pathname))) return url;
      const next = new URL(url);
      next.pathname = isHome ? `/${slug}` : `/${slug}${url.pathname}`;
      return next;
    },
  };
}
