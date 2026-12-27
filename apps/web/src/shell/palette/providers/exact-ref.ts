import { formatRef, parseRef } from '@wrapt/api-client/refs';
import type { RefResolver } from '../../refs/types';
import type { PaletteItem } from '../types';
import { resolvedRow } from './resolved';

/**
 * The canonical ref (with its anchor, if any) when the whole query is a ref (SHL-FR-12:
 * `T-205`, `ab-14`, `L-3/run-42`, `PC-88`, `stripe:acme:cus_123`), else `null`.
 */
export function exactRefOf(query: string): string | null {
  const text = query.trim();
  if (text === '') return null;
  const parsed = parseRef(text);
  return parsed.ok ? formatRef(parsed.value) : null;
}

/** The row shown at once, before the lookup answers. */
export function pendingExactRow(ref: string): PaletteItem {
  return { id: `ref:${ref}`, kind: 'exact', title: ref, ref, state: 'pending' };
}

/** The row shown when the lookup failed; activating it looks the ref up again. */
export function failedExactRow(ref: string): PaletteItem {
  return {
    id: 'exact:retry',
    kind: 'command',
    title: `${ref} · could not be looked up`,
    subtitle: 'Press Enter to retry',
    state: 'unavailable',
  };
}

/** Asks the resolver for the ref's current title and state. */
export async function resolveExactRow(
  resolver: RefResolver,
  ref: string,
  signal: AbortSignal,
): Promise<PaletteItem> {
  const resolved = await resolver.resolve(ref, { signal });
  return resolvedRow('ref', 'exact', ref, resolved);
}
