/** ADR-0008 "Reading": the resolve states, used verbatim (SHL-FR-21). */
export type ResolveState =
  'active' | 'archived' | 'deleted' | 'merged' | 'restricted' | 'unavailable';

/** `GET /api/v1/refs/{ref}` (ADR-0008, ADR-0026 step 3). */
export interface ResolvedRef {
  /** The ref as asked (canonical form without its anchor). */
  ref: string;
  /** The survivor for `merged`, the target for an alias, else equal to `ref`. */
  canonical_ref: string;
  id: string | null;
  module: string | null;
  entity_type: string | null;
  /** Never set for `restricted` and `unavailable`. */
  title: string | null;
  chip_state: string | null;
  state: ResolveState;
  /** Where the entity lives. The shell follows it only when it passes the guards. */
  url: string | null;
  /** Set when the ask was an alias of `canonical_ref`. */
  redirected_from?: string;
  /** `deleted` only: whether the caller may restore the entity. */
  can_restore?: boolean;
  /**
   * The project the entity lives in (PJ1b; ADR-0112): present only when the caller can see that
   * project. The generated client lacks it until PJ1b, so it is typed here.
   */
  project?: { id: string; slug: string; name: string };
  /**
   * The other projects the entity is shared with that the caller is a member of (PJ4S: a
   * meeting); the home project stays in `project`.
   */
  shared_projects?: { id: string; slug: string; name: string }[];
}

export interface ResolveOptions {
  signal?: AbortSignal;
}

/** Resolves one ref for the current caller. The real implementation arrives with KR10. */
export interface RefResolver {
  resolve: (ref: string, options?: ResolveOptions) => Promise<ResolvedRef>;
}

/** The answer for an unreadable or nonexistent ref: identical in both cases (ADR-0008 `unavailable`). */
export function unavailableRef(ref: string): ResolvedRef {
  return {
    ref,
    canonical_ref: ref,
    id: null,
    module: null,
    entity_type: null,
    title: null,
    chip_state: null,
    state: 'unavailable',
    url: null,
  };
}
