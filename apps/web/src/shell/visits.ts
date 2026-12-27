/**
 * Recent items on the server, "visits" (plan home-launchpad E8, HL1). The shell records that the
 * person opened an entity in two places, so no module has to remember to: the router (a page whose
 * location is a registered `RefSpec.route`, through `VisitTracker`) and the peek host (every kind
 * whose spec has a `Peek`). Each goes through `useEntityVisit`, which is shell-internal: it is not
 * exported to modules through `@/shell/sdk`. A module that lists the visits of its own kind (Notes'
 * Recents) gets only `onVisitRecorded` (`visit-events.ts`), to read its list again.
 *
 * The recorder posts `POST /api/v1/me/visits {ref}`; the server resolves the ref with the person's
 * access and files it under the entity's project. A repeat of the same ref within five minutes is
 * not sent again, and nothing is ever sent for a guest. Titles are never stored: whoever lists the
 * visits resolves each ref again (the palette's recents, Home's Jump back in).
 */
import { useRouterState } from '@tanstack/react-router';
import { ApiError } from '@wrapt/api-client/query';
import { parseRef, refIdentity, type KeyRef } from '@wrapt/api-client/refs';
import { useEffect, useMemo } from 'react';
import type { ModuleRegistry } from './registry';
import type { AnyRefSpec, RefRoute } from './sdk/manifest';
import { useShellServices, type ShellServices } from './services';
import type { CurrentUser } from './user';
import { announceVisit } from './visit-events';

/** A repeat of the same ref within this window is not recorded again. */
export const VISIT_REPEAT_MS = 5 * 60 * 1000;

export interface VisitRecorder {
  /** Records that the person opened `ref` (any spelling of a key ref; the anchor is dropped). */
  record: (ref: string) => void;
}

export interface VisitRecorderOptions {
  user: Pick<CurrentUser, 'role'>;
  /** Sends one canonical ref (`POST /api/v1/me/visits`). */
  post: (ref: string) => Promise<void>;
  /** Defaults to `Date.now`. */
  now?: () => number;
}

/**
 * Whether a failed post may be tried again on the next open: the server could not be reached or
 * did not answer. A refusal (the ref is not visible to her, or malformed) is remembered for the
 * window like a success, so the same open is not sent again and again.
 */
function retryable(error: unknown): boolean {
  if (!(error instanceof ApiError)) return true;
  return error.retryable || error.kind === 'unauthenticated' || error.kind === 'offline';
}

export function createVisitRecorder({
  user,
  post,
  now = () => Date.now(),
}: VisitRecorderOptions): VisitRecorder {
  const last = new Map<string, number>();
  return {
    record: (ref) => {
      if (user.role === 'guest') return;
      const parsed = parseRef(ref);
      if (!parsed.ok || parsed.value.type !== 'key') return;
      const canonical = refIdentity(parsed.value);
      const at = now();
      const before = last.get(canonical);
      if (before !== undefined && at - before < VISIT_REPEAT_MS) return;
      last.set(canonical, at);
      post(canonical).catch((error: unknown) => {
        if (retryable(error) && last.get(canonical) === at) last.delete(canonical);
      });
    },
  };
}

/** One recorder per set of services (one per page load), so the repeat window spans the app. */
const recorders = new WeakMap<ShellServices, VisitRecorder>();

function recorderOf(services: ShellServices): VisitRecorder {
  let recorder = recorders.get(services);
  if (!recorder) {
    recorder = createVisitRecorder({
      user: services.user,
      post: async (ref) => {
        await services.api.recordVisit(ref);
        announceVisit(ref);
      },
    });
    recorders.set(services, recorder);
  }
  return recorder;
}

/** Records a visit of `ref` when it is set or changes (the recorder drops repeats). */
export function useEntityVisit(ref: string | undefined): void {
  const services = useShellServices();
  useEffect(() => {
    if (ref !== undefined) recorderOf(services).record(ref);
  }, [services, ref]);
}

/** What the matcher reads of one route match: TanStack Router's `fullPath`, `params`, `search`. */
export interface LocationMatch {
  fullPath: string;
  params: Readonly<Record<string, unknown>>;
  search: Readonly<Record<string, unknown>>;
}

/** Where a sample ref's parts show up in a `RefSpec.route` result. */
type Slot =
  | { kind: 'ref' }
  | { kind: 'key' }
  | { kind: 'number' }
  | { kind: 'child' }
  | { kind: 'childKey' }
  | { kind: 'literal'; value: string };

interface Template {
  spec: AnyRefSpec;
  /** The child kind of the sample (`run` for `L-…/run-…`), or none for a plain key. */
  childKind: string | undefined;
  to: string;
  params: readonly (readonly [string, Slot])[];
  search: readonly (readonly [string, Slot])[];
}

/** Numbers no real route parameter is likely to equal, so each part of the sample is found. */
const SAMPLE_NUMBER = 987_654_321;
const SAMPLE_CHILD = 123_456_789;

/** The route a spec gives a sample ref; `undefined` when it refuses it (a kind it does not route). */
function sampleRoute(spec: AnyRefSpec, sample: string): RefRoute | undefined {
  const parsed = parseRef(sample);
  if (!parsed.ok || parsed.value.type !== 'key') return undefined;
  try {
    return spec.route(sample, parsed.value);
  } catch {
    return undefined;
  }
}

function templatesOf(spec: AnyRefSpec): Template[] {
  const key = `${spec.prefix}-${String(SAMPLE_NUMBER)}`;
  const kinds = [undefined, ...Object.keys(spec.childCollections ?? {})];
  const out: Template[] = [];
  for (const childKind of kinds) {
    const childKey = childKind ? `${childKind}-${String(SAMPLE_CHILD)}` : undefined;
    const sample = childKey ? `${key}/${childKey}` : key;
    const route = sampleRoute(spec, sample);
    if (!route) continue;
    const slot = (value: string): Slot => {
      if (value === sample) return { kind: 'ref' };
      if (value === key) return { kind: 'key' };
      if (value === String(SAMPLE_NUMBER)) return { kind: 'number' };
      if (childKey !== undefined && value === String(SAMPLE_CHILD)) return { kind: 'child' };
      if (childKey !== undefined && value === childKey) return { kind: 'childKey' };
      return { kind: 'literal', value };
    };
    out.push({
      spec,
      childKind,
      to: route.to,
      params: Object.entries(route.params ?? {}).map(([name, v]) => [name, slot(v)] as const),
      search: Object.entries(route.search ?? {}).map(([name, v]) => [name, slot(v)] as const),
    });
  }
  return out;
}

/** A route parameter or search value as text; anything else matches nothing. */
function text(value: unknown): string | undefined {
  if (typeof value === 'string') return value;
  if (typeof value === 'number' && Number.isFinite(value)) return String(value);
  return undefined;
}

/** `/tasks/` and `/tasks` are the same pattern. */
function normalize(path: string): string {
  return path.length > 1 && path.endsWith('/') ? path.slice(0, -1) : path;
}

function refOf(template: Template, match: LocationMatch): string | undefined {
  if (normalize(match.fullPath) !== template.to) return undefined;
  const parts: Partial<Record<Exclude<Slot['kind'], 'literal'>, string>> = {};
  const read = (entries: Template['params'], values: LocationMatch['params']): boolean => {
    for (const [name, slot] of entries) {
      const value = text(values[name]);
      if (value === undefined) return false;
      if (slot.kind === 'literal') {
        if (value !== slot.value) return false;
      } else {
        parts[slot.kind] = value;
      }
    }
    return true;
  };
  if (!read(template.params, match.params) || !read(template.search, match.search)) {
    return undefined;
  }
  const { prefix } = template.spec;
  const key = parts.key ?? (parts.number === undefined ? undefined : `${prefix}-${parts.number}`);
  const child =
    parts.childKey ??
    (parts.child === undefined || template.childKind === undefined
      ? undefined
      : `${template.childKind}-${parts.child}`);
  const candidate =
    parts.ref ?? (key === undefined ? undefined : child === undefined ? key : `${key}/${child}`);
  if (candidate === undefined) return undefined;
  const parsed = parseRef(candidate);
  if (!parsed.ok || parsed.value.type !== 'key') return undefined;
  const ref: KeyRef = parsed.value;
  if (ref.prefix !== prefix || ref.child?.kind !== template.childKind) return undefined;
  return refIdentity(ref);
}

/**
 * The ref a resolved location opens, or `undefined` for a page that is no entity. It inverts every
 * registered `RefSpec.route` (the modules' and the shell's `PC`): each spec is asked once for the
 * route of a sample ref (a plain key, and one child per kind in `childCollections`), and a location
 * whose deepest matching route has that pattern and those literal parameters yields the ref its
 * parameters spell. A new module is therefore covered by construction.
 */
export function createVisitMatcher(
  registry: ModuleRegistry,
): (matches: readonly LocationMatch[]) => string | undefined {
  const templates = registry.refSpecs().flatMap(templatesOf);
  return (matches) => {
    for (let i = matches.length - 1; i >= 0; i -= 1) {
      const match = matches[i];
      if (!match) continue;
      for (const template of templates) {
        const ref = refOf(template, match);
        if (ref !== undefined) return ref;
      }
    }
    return undefined;
  };
}

/**
 * The router subscriber (mounted once in the app frame): records a visit of the entity the
 * resolved location shows. Renders nothing.
 */
export function VisitTracker() {
  const { registry } = useShellServices();
  const match = useMemo(() => createVisitMatcher(registry), [registry]);
  const ref = useRouterState({
    select: (s) => match(s.matches as unknown as readonly LocationMatch[]),
  });
  useEntityVisit(ref);
  return null;
}
