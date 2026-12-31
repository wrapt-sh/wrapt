import { parseRef, refIdentity } from '@wrapt/api-client/refs';
import { contactHome, crmVisible, isContactRef } from '../directory/contact-home';
import type { Viewer } from '../gating';
import type { ShellServices } from '../services';
import { navigationAnchors, resolveRefRoute, type RefLocationInput } from './resolve-route';
import { unavailableRef, type ResolvedRef } from './types';

/** At most this many merge or alias hops are followed (ADR-0026 step 3). */
export const MAX_HOPS = 2;

export type RefOutcome =
  /** Replace-redirect. `to` is a route pattern (known prefix) or a concrete in-app path (resolver url). */
  | {
      kind: 'redirect';
      to: string;
      params?: Record<string, string> | undefined;
      search: Record<string, string | number>;
      hash: string | undefined;
      /** The slug of the project the entity lives in (projects on, PJ2 D2): the route commits it first. */
      project?: string;
    }
  /** Render the state view (SHL-FR-21). */
  | { kind: 'state'; resolved: ResolvedRef }
  /** The entity is in a project the person cannot see: the generic no-access state, no title. */
  | { kind: 'no_access'; projectName: string };

type Shell = Pick<ShellServices, 'registry' | 'refs' | 'user' | 'features'>;

export interface FollowArgs {
  input: RefLocationInput;
  shell: Shell;
  /** `location.origin`, for the url guard. */
  origin: string;
  signal?: AbortSignal;
  /**
   * Whether projects are on and the slugs of the person's projects (the bootstrap). Absent or not
   * enabled: refs resolve exactly as before and the answer's `project` is ignored.
   */
  projects?: { enabled: boolean; slugs: readonly string[] };
  /**
   * The slug of the project the person works in now. A meeting shared with it opens there
   * (PJ4S); otherwise the home project stays canonical.
   */
  currentProject?: string;
}

/**
 * A resolver `url` is followed only when it stays in the app: same origin, http(s), and not
 * under `/r/` (which would loop). Anything else leaves the entity's state view in place.
 */
export function safeAppUrl(url: string | null, origin: string): URL | undefined {
  if (!url) return undefined;
  try {
    const parsed = new URL(url, origin);
    if (parsed.origin !== origin) return undefined;
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return undefined;
    const paths = [parsed.pathname];
    try {
      paths.push(decodeURIComponent(parsed.pathname));
    } catch {
      return undefined;
    }
    // The router matches `/r/$` case-insensitively, so `/R/x` would loop as well.
    if (paths.some((p) => /^\/r(\/|$)/i.test(p))) return undefined;
    return parsed;
  } catch {
    return undefined;
  }
}

/**
 * ADR-0026 `/r/` resolution, steps 1 to 4, as one async function: a known prefix redirects at
 * once; everything else asks the resolver and follows `merged`, aliases and a safe `url`, keeping
 * `t` and the hash. A person or an organization is always asked for: the CRM or the shell's panel
 * opens it, and the server knows which. Resolver errors propagate (the route shows Retry).
 */
export async function followRef({
  input,
  shell,
  origin,
  signal,
  projects,
  currentProject,
}: FollowArgs): Promise<RefOutcome> {
  const viewer: Viewer = { role: shell.user.role, features: shell.features };
  const projectsOn = projects?.enabled === true;
  // With projects on, a known prefix is resolved too: only the server knows which project the
  // entity is in. Its module redirect stays as the answer when the server names no project.
  let shortcut = undefined as RefOutcome | undefined;
  const route = (at: RefLocationInput) => {
    const first = resolveRefRoute(at, shell.registry, viewer);
    const contact = !__WRAPT_CORE__ && isContactRef(at.splat);
    if ((!projectsOn && !contact) || first.kind !== 'redirect') return first;
    const parsed = parseRef(at.splat);
    if (!parsed.ok) return first;
    shortcut = contact ? undefined : first;
    return {
      kind: 'resolve' as const,
      ref: refIdentity(parsed.value),
      ...navigationAnchors(parsed, at),
    };
  };
  let routed = route(input);
  const seen = new Set<string>();
  let hops = 0;

  for (;;) {
    if (routed.kind === 'invalid') return { kind: 'state', resolved: unavailableRef('') };
    if (routed.kind === 'redirect') return routed;

    const { ref, t, hash } = routed;
    seen.add(ref);
    const resolved = await shell.refs.resolve(ref, signal ? { signal } : undefined);

    const moved =
      resolved.state === 'merged' ||
      (resolved.redirected_from !== undefined && resolved.canonical_ref !== ref);
    if (moved) {
      hops += 1;
      const next = resolved.canonical_ref;
      const nextIdentity = next.split(/[@#]/)[0] ?? next;
      if (hops > MAX_HOPS || seen.has(nextIdentity)) {
        return { kind: 'state', resolved: unavailableRef(ref) };
      }
      // Step 2 again for the survivor; a ref anchor on it overrides the incoming ones.
      routed = route({ splat: next, t, hash });
      continue;
    }

    const home = projectsOn ? resolved.project : undefined;
    // A meeting shared with the project the person is in opens there; home stays canonical.
    const member =
      projectsOn && currentProject !== undefined && projects.slugs.includes(currentProject);
    const sharedHere = member
      ? resolved.shared_projects?.find((p) => p.slug === currentProject)
      : undefined;
    const project = sharedHere ?? home;
    if (projectsOn && !project && shortcut) return shortcut;
    const readable = resolved.state === 'active' || resolved.state === 'archived';
    if (project && !readable && !(projects?.slugs.includes(project.slug) ?? false)) {
      return { kind: 'no_access', projectName: project.name };
    }

    if (readable) {
      const inPanel =
        !__WRAPT_CORE__ &&
        isContactRef(ref) &&
        contactHome(resolved, crmVisible(shell.registry, viewer)) === 'panel';
      const url = safeAppUrl(inPanel ? `/?peek=${ref}` : resolved.url, origin);
      if (url) {
        const search: Record<string, string | number> = Object.fromEntries(url.searchParams);
        if (t !== undefined) search['t'] = t;
        return {
          kind: 'redirect',
          to: url.pathname,
          search,
          // The fragment the visitor asked for wins; the resolver's is only a fallback.
          hash: hash || (url.hash ? url.hash.slice(1) : undefined),
          ...(project ? { project: project.slug } : {}),
        };
      }
    }
    return { kind: 'state', resolved };
  }
}
