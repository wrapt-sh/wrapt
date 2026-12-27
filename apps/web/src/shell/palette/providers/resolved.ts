import type { ResolvedRef } from '../../refs/types';
import type { PaletteItem } from '../types';

/**
 * A resolver answer as a palette row, in the words of SHL-FR-21: "C-41 · no access" without a
 * title, "T-12 · deleted", "Not found" for an unreadable or nonexistent ref (nothing echoed).
 */
export function resolvedRow(
  idPrefix: 'ref' | 'recent',
  kind: 'exact' | 'recent',
  ref: string,
  resolved: ResolvedRef,
): PaletteItem {
  const base = { id: `${idPrefix}:${ref}`, kind, ref } as const;
  const where = [resolved.module, resolved.entity_type].filter(Boolean).join(' · ');
  switch (resolved.state) {
    case 'active':
    case 'archived':
      return {
        ...base,
        title: resolved.title ?? ref,
        subtitle: [ref, resolved.entity_type, resolved.state === 'archived' ? 'archived' : null]
          .filter(Boolean)
          .join(' · '),
        state: resolved.state,
      };
    case 'restricted':
      return {
        ...base,
        title: `${resolved.ref} · no access`,
        ...(where ? { subtitle: where } : {}),
        state: 'restricted',
      };
    case 'deleted':
      return {
        ...base,
        title: `${resolved.ref} · deleted`,
        ...(where ? { subtitle: where } : {}),
        state: 'deleted',
      };
    case 'merged':
      return {
        ...base,
        title: resolved.canonical_ref,
        subtitle: `${ref} was merged`,
        state: 'merged',
      };
    case 'unavailable':
      return { ...base, title: 'Not found', state: 'unavailable' };
  }
}
