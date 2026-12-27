import { parseRef, refIdentity } from '@wrapt/api-client/refs';
import type { RefResolver, ResolvedRef } from '../refs/types';
import type { CurrentUser } from '../user';
import { abortError, delay } from './abort';

export interface MockRefResolverOptions {
  /** The caller; the server decides visibility, so the mock does too. */
  user: Pick<CurrentUser, 'role' | 'dataClasses'>;
  /** Response time in ms (0 in tests, 120 in the app). */
  delayMs?: number;
  /** Return an error to make every call reject (for the error view). */
  fail?: () => Error | undefined;
}

/**
 * Unknown, or not visible to the caller: identical for private and nonexistent entities
 * (ADR-0008 `unavailable`), so nothing but the asked ref is echoed.
 */
function unavailable(ref: string): ResolvedRef {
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

/**
 * A caller-aware stand-in for `GET /api/v1/refs/{ref}` (ADR-0008). Covers every state:
 * `T-205` active, `T-12` deleted, `C-41` restricted for a member without `dc:crm.pii` and
 * unavailable for a guest, `C-912` merged into `C-7`, an alias, an external ref, and the guard
 * cases `C-90`/`C-91` (merge cycle) and `T-300`..`T-304` (urls the shell must not follow).
 */
export function createMockRefResolver({
  user,
  delayMs = 0,
  fail,
}: MockRefResolverOptions): RefResolver {
  return {
    async resolve(input, options) {
      const signal = options?.signal;
      await delay(delayMs, signal);
      if (signal?.aborted) throw abortError();
      const error = fail?.();
      if (error) throw error;

      const parsed = parseRef(input);
      if (!parsed.ok) return unavailable(input);
      const ref = refIdentity(parsed.value);
      const f = await import('./fixtures');

      const external = f.EXTERNAL[ref] ?? f.EXTERNAL[ref.toLowerCase()];
      if (parsed.value.type === 'external') {
        if (!external || user.role === 'guest') return unavailable(ref);
        return {
          ref,
          canonical_ref: ref,
          id: ref,
          module: 'revenue',
          entity_type: 'customer',
          title: external.title,
          chip_state: 'active',
          state: 'active',
          url: external.url,
        };
      }

      const mergedInto = f.MERGED[ref];
      if (mergedInto && user.role !== 'guest') {
        return {
          ref,
          canonical_ref: mergedInto,
          id: null,
          module: 'crm',
          entity_type: 'company',
          title: null,
          chip_state: 'merged',
          state: 'merged',
          url: null,
        };
      }

      const aliasOf = f.ALIASES[ref];
      if (aliasOf) {
        const target = f.ENTITIES.find((e) => e.ref === aliasOf);
        if (target) {
          return {
            ref,
            canonical_ref: target.ref,
            id: target.ref,
            module: target.module,
            entity_type: target.kind,
            title: target.title,
            chip_state: target.status,
            state: 'active',
            url: target.url,
            redirected_from: ref,
          };
        }
      }

      const unsafe = f.UNSAFE_URLS[ref] ?? f.FRAGMENT_URLS[ref];
      if (unsafe) {
        return {
          ref,
          canonical_ref: ref,
          id: ref,
          module: 'tasks',
          entity_type: 'task',
          title: `Task with an unsafe url (${ref})`,
          chip_state: 'active',
          state: 'active',
          url: unsafe,
        };
      }

      const entity = f.ENTITIES.find((e) => e.ref === ref);
      if (!entity) return unavailable(ref);

      if (entity.dataClass && !(user.dataClasses ?? []).includes(entity.dataClass)) {
        // A guest must not learn that a gated entity exists (PRD-00 section 11, ADR-0009).
        if (user.role === 'guest') return unavailable(ref);
        return {
          ref,
          canonical_ref: ref,
          id: ref,
          module: entity.module,
          entity_type: entity.kind,
          title: null,
          chip_state: 'restricted',
          state: 'restricted',
          url: null,
        };
      }

      if (entity.state === 'deleted') {
        return {
          ref,
          canonical_ref: ref,
          id: ref,
          module: entity.module,
          entity_type: entity.kind,
          title: null,
          chip_state: 'deleted',
          state: 'deleted',
          url: null,
          can_restore: entity.can_restore ?? false,
        };
      }

      return {
        ref,
        canonical_ref: ref,
        id: ref,
        module: entity.module,
        entity_type: entity.kind,
        title: entity.title,
        chip_state: entity.status,
        state: entity.state ?? 'active',
        url: entity.url,
      };
    },
  };
}
