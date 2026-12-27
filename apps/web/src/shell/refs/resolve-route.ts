import { parseRef, refIdentity } from '@wrapt/api-client/refs';
import type { Viewer } from '../gating';
import type { ModuleRegistry } from '../registry';

/** What the `/r/$` route knows when it starts: the splat, `?t=` and the URL hash. */
export interface RefLocationInput {
  /**
   * `_splat` as the router gives it. TanStack Router 1.171 applies `decodeURIComponent` to a splat
   * once while matching (`/r/L-3%2Frun-42` arrives as `L-3/run-42`, `%23` as `#`, `%2525` as
   * `%25`), so the route must not decode again; a path with a malformed escape never matches
   * `/r/$` and falls to the not-found view (which renders "Not found" under `/r/`). The journey
   * tests pin all three.
   */
  splat: string;
  /** `?t=` in seconds. */
  t?: number | undefined;
  /** The URL hash, without `#`. */
  hash?: string | undefined;
}

export type RefRouteResult =
  /** Not a ref: the "Not found" state. */
  | { kind: 'invalid' }
  /** A prefix the viewer's modules (or the shell) own: replace-redirect to the module route. */
  | {
      kind: 'redirect';
      to: string;
      params?: Record<string, string> | undefined;
      search: Record<string, string | number>;
      hash: string | undefined;
    }
  /** Unknown prefix, a gated module's prefix, or an external ref: ask the resolver. */
  | { kind: 'resolve'; ref: string; t: number | undefined; hash: string | undefined };

/** The anchors of a parsed ref, falling back to `?t=` and the URL hash (the ref's anchor wins). */
export function navigationAnchors(
  parsed: ReturnType<typeof parseRef>,
  fallback: { t?: number | undefined; hash?: string | undefined },
): { t: number | undefined; hash: string | undefined } {
  const anchor = parsed.ok && parsed.value.type === 'key' ? parsed.value.anchor : undefined;
  return {
    t: anchor?.type === 'time' ? anchor.seconds : fallback.t,
    hash: anchor?.type === 'fragment' ? anchor.fragment : fallback.hash || undefined,
  };
}

/**
 * Steps 1 and 2 of the `/r/` resolution (ADR-0026, plan 4.3): parse the splat, then
 * either map a known prefix to its module route or hand the canonical ref to the resolver.
 * Pure: no router, no network.
 */
export function resolveRefRoute(
  input: RefLocationInput,
  registry: ModuleRegistry,
  viewer: Viewer,
): RefRouteResult {
  const decoded = input.splat;
  const parsed = parseRef(decoded);
  if (!parsed.ok) return { kind: 'invalid' };

  const { t, hash } = navigationAnchors(parsed, input);
  const target = registry.routeForRef(decoded, viewer);
  if (target) {
    return {
      kind: 'redirect',
      to: target.to,
      params: target.params,
      search: { ...target.search, ...(t === undefined ? {} : { t }) },
      hash,
    };
  }
  return { kind: 'resolve', ref: refIdentity(parsed.value), t, hash };
}
