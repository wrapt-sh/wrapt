import type { ModuleRegistry } from '@/shell/registry';
import type { LaunchPill } from '@/shell/sdk/manifest';
import { refOwner } from './launch-modes';

export { fillPillTitles } from './pill-titles';

/** At most this many pills in the box (plan E3). */
export const MAX_PILLS = 10;

/** A pill for `ref`, its kind from the ref spec that claims the prefix. */
export function pillOf(registry: ModuleRegistry, ref: string, title: string | null): LaunchPill {
  return { ref, kind: refOwner(registry, ref)?.kind ?? null, title };
}
